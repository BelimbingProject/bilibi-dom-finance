//! A document that takes part of another: a credit note takes part of its
//! invoice, a delivery's invoice part of its sales order. Rounding each part
//! alone would leave the parts a cent over or under the whole, so a part is
//! what is due so far less what earlier parts took, and the part that
//! completes a line takes what is left of it (Bilibi ADR 48, `Places::rest`).
use crate::{
    orders,
    store::{self, TAX},
    Result,
};
use bilibi_agent_api::OperationClient;
use bilibi_currency::{Places, Share};
use bilibi_database::Error;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::Row;

/// One line of a document, as far as its amounts go. A part takes from the
/// line of the whole with the same description, unit price and tax code.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pub description: String,
    pub unit_price: Decimal,
    pub price_includes_tax: bool,
    pub tax_code_id: Option<i64>,
    pub quantity: Decimal,
    pub amount: Decimal,
    pub tax: Decimal,
}
impl Part {
    fn same(&self, other: &Self) -> bool {
        self.description.trim() == other.description.trim()
            && self.unit_price == other.unit_price
            && self.price_includes_tax == other.price_includes_tax
            && self.tax_code_id == other.tax_code_id
    }
    fn of(row: &Row) -> Self {
        Self {
            description: row.get(0),
            unit_price: row.get(1),
            tax_code_id: row.get(2),
            quantity: row.get(3),
            amount: row.get(4),
            tax: row.get(5),
            price_includes_tax: row.get(6),
        }
    }
}

/// A line of the whole, and what other documents already took of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WholeLine {
    pub description: String,
    pub unit_price: Decimal,
    #[serde(default)]
    pub price_includes_tax: bool,
    pub tax_code_id: Option<i64>,
    pub quantity: Decimal,
    pub amount: Decimal,
    pub tax_amount: Decimal,
    pub taken_quantity: Decimal,
    pub taken_amount: Decimal,
    pub taken_tax_amount: Decimal,
}
impl WholeLine {
    fn is(&self, part: &Part) -> bool {
        self.description.trim() == part.description.trim()
            && self.unit_price == part.unit_price
            && self.price_includes_tax == part.price_includes_tax
            && self.tax_code_id == part.tax_code_id
    }
}

/// A tax code of the whole, and what other documents already took of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WholeTax {
    pub tax_code_id: i64,
    pub taxable_amount: Decimal,
    pub tax_amount: Decimal,
    pub taken_taxable_amount: Decimal,
    pub taken_tax_amount: Decimal,
}

/// The invoice or sales order a document takes part of, without what the
/// document itself takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whole {
    /// `invoice` or `sales_order`.
    pub kind: String,
    pub lines: Vec<WholeLine>,
    /// Only an invoice's: a credit note may also take value back without
    /// naming a line of the invoice, while a delivery's invoice may add
    /// charges its order does not have.
    pub taxes: Vec<WholeTax>,
}

impl Whole {
    fn new(
        kind: &str,
        whole: &[Part],
        taken: &[Part],
        positions: Option<&[Option<usize>]>,
    ) -> Self {
        let mut lines: Vec<WholeLine> = Vec::new();
        let mut taxes: Vec<WholeTax> = Vec::new();
        for (index, part) in whole.iter().enumerate() {
            if let Some(id) = part.tax_code_id.filter(|_| kind == "invoice") {
                match taxes.iter_mut().find(|tax| tax.tax_code_id == id) {
                    Some(tax) => {
                        tax.taxable_amount += part.amount;
                        tax.tax_amount += part.tax;
                    }
                    None => taxes.push(WholeTax {
                        tax_code_id: id,
                        taxable_amount: part.amount,
                        tax_amount: part.tax,
                        taken_taxable_amount: Decimal::ZERO,
                        taken_tax_amount: Decimal::ZERO,
                    }),
                }
            }
            if positions.is_none() && whole[..index].iter().any(|earlier| earlier.same(part)) {
                continue;
            }
            let mut line = WholeLine {
                description: part.description.clone(),
                unit_price: part.unit_price,
                price_includes_tax: part.price_includes_tax,
                tax_code_id: part.tax_code_id,
                quantity: Decimal::ZERO,
                amount: Decimal::ZERO,
                tax_amount: Decimal::ZERO,
                taken_quantity: Decimal::ZERO,
                taken_amount: Decimal::ZERO,
                taken_tax_amount: Decimal::ZERO,
            };
            if positions.is_some() {
                line.quantity = part.quantity;
                line.amount = part.amount;
                line.tax_amount = part.tax;
            } else {
                for same in whole.iter().filter(|other| other.same(part)) {
                    line.quantity += same.quantity;
                    line.amount += same.amount;
                    line.tax_amount += same.tax;
                }
            }
            let match_unidentified =
                positions.is_none() || whole.iter().filter(|other| other.same(part)).count() == 1;
            for (taken_index, same) in taken.iter().enumerate() {
                let matches = match positions.and_then(|positions| positions[taken_index]) {
                    Some(position) => position == index + 1,
                    None => match_unidentified && same.same(part),
                };
                if matches {
                    line.taken_quantity += same.quantity;
                    line.taken_amount += same.amount;
                    line.taken_tax_amount += same.tax;
                }
            }
            lines.push(line);
        }
        for part in taken {
            if let Some(tax) = taxes
                .iter_mut()
                .find(|tax| Some(tax.tax_code_id) == part.tax_code_id)
            {
                tax.taken_taxable_amount += part.amount;
                tax.taken_tax_amount += part.tax;
            }
        }
        Self {
            kind: kind.into(),
            lines,
            taxes,
        }
    }

    /// Gives each part, which comes in rounded alone, its amount and tax as a
    /// share of the whole. A part of no line of the whole, or beyond its
    /// quantity, keeps its own.
    pub(crate) fn share(&self, places: Places, parts: &mut [Part]) {
        self.share_lines(places, parts, None);
    }

    pub(super) fn share_lines(
        &self,
        places: Places,
        parts: &mut [Part],
        positions: Option<&[usize]>,
    ) {
        let mut lines = self.lines.clone();
        for (index, part) in parts.iter_mut().enumerate() {
            let line = if let Some(positions) = positions {
                positions[index]
                    .checked_sub(1)
                    .and_then(|position| lines.get_mut(position))
            } else {
                lines.iter_mut().find(|line| line.is(part))
            };
            let Some(line) = line else {
                continue;
            };
            line.taken_quantity += part.quantity;
            if line.taken_quantity <= line.quantity {
                let share = Share {
                    done: line.taken_quantity,
                    of: line.quantity,
                };
                let amount = places.rest(line.amount, line.taken_amount, share);
                let tax = places.rest(line.tax_amount, line.taken_tax_amount, share);
                if let (Some(amount), Some(tax)) = (amount, tax) {
                    if amount >= Decimal::ZERO && tax >= Decimal::ZERO {
                        part.amount = amount;
                        part.tax = tax;
                    }
                }
            }
            line.taken_amount += part.amount;
            line.taken_tax_amount += part.tax;
        }
        for tax in &self.taxes {
            let own = |part: &&mut Part| part.tax_code_id == Some(tax.tax_code_id);
            let (mut taxable, mut charged) = (Decimal::ZERO, Decimal::ZERO);
            for part in parts.iter_mut().filter(own) {
                taxable += part.amount;
                charged += part.tax;
            }
            let base_left = tax.taxable_amount - tax.taken_taxable_amount;
            let tax_left = tax.tax_amount - tax.taken_tax_amount;
            if taxable > base_left || tax_left < Decimal::ZERO {
                continue;
            }
            let due = if taxable == base_left {
                tax_left
            } else {
                charged.min(tax_left)
            };
            if due == charged {
                continue;
            }
            let weights: Vec<Decimal> = parts
                .iter_mut()
                .filter(own)
                .map(|part| part.amount)
                .collect();
            for (part, share) in parts
                .iter_mut()
                .filter(own)
                .zip(places.split(due, &weights).unwrap_or_default())
            {
                part.tax = share;
            }
        }
    }
}

const PART: &str = "l.description,l.unit_price,l.tax_code_id,l.quantity,l.amount,l.tax_amount,l.price_includes_tax";

/// The issued invoice `invoice` with what its credit notes took, drafts
/// included and `except` left out.
pub(crate) async fn of_invoice(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    invoice: i64,
    except: Option<i64>,
) -> Result<Whole> {
    invoice_whole(client, tenant, company, invoice, except, false).await
}

pub(super) async fn invoice_whole(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    invoice: i64,
    except: Option<i64>,
    identified: bool,
) -> Result<Whole> {
    let whole: Vec<Part> = client
        .query(
            &format!("SELECT {PART} FROM finance_receivables_document_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.document_id=$3 ORDER BY l.line_number"),
            &[&tenant, &company, &invoice],
        )
        .await?
        .iter()
        .map(Part::of)
        .collect();
    let rows = client
        .query(
            &format!("SELECT {PART}, CASE WHEN $5 THEN (c.quantities->(l.line_number-1)->>'invoice_line_number')::integer END
                FROM finance_receivables_document_lines l
                JOIN finance_receivables_documents d ON d.id=l.document_id AND d.tenant_id=$1 AND d.company_id=$2
                LEFT JOIN finance_receivables_return_credits c ON $5 AND c.document_id=d.id AND c.tenant_id=$1 AND c.company_id=$2
                WHERE l.tenant_id=$1 AND l.company_id=$2 AND d.credited_document_id=$3 AND d.kind='credit_note'
                  AND d.status<>'discarded' AND d.id<>COALESCE($4::bigint,0) ORDER BY l.id"),
            &[&tenant, &company, &invoice, &except, &identified],
        )
        .await?;
    let taken: Vec<_> = rows.iter().map(Part::of).collect();
    let positions: Vec<_> = rows
        .iter()
        .map(|row| {
            row.get::<_, Option<i32>>(7)
                .and_then(|n| usize::try_from(n).ok())
        })
        .collect();
    Ok(Whole::new(
        "invoice",
        &whole,
        &taken,
        identified.then_some(positions.as_slice()),
    ))
}

/// The confirmed sales order `order` with what its deliveries' invoices took,
/// drafts included and `except` left out. An order line that cannot be read as
/// an invoice line is not part of the whole.
pub(crate) async fn of_order(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    order: i64,
    except: Option<i64>,
    places: Places,
) -> Result<Whole> {
    let codes = store::list(client, TAX, tenant, company).await?;
    let mut whole = Vec::new();
    for row in client
        .query(
            "SELECT p.payload->'lines'->0 FROM finance_receivables_sales_order_parts p JOIN finance_receivables_sales_orders o ON o.id=p.sales_order_id AND o.tenant_id=$1 AND o.company_id=$2 WHERE p.tenant_id=$1 AND p.company_id=$2 AND o.order_id=$3 ORDER BY p.part_index",
            &[&tenant, &company, &order],
        )
        .await?
    {
        let line = row.get::<_, Option<Value>>(0).unwrap_or_default();
        whole.extend(ordered(&line, &codes, places));
    }
    let taken: Vec<Part> = client
        .query(
            &format!("SELECT {PART} FROM finance_receivables_document_lines l JOIN finance_receivables_documents d ON d.id=l.document_id AND d.tenant_id=$1 AND d.company_id=$2 JOIN finance_receivables_sales_deliveries s ON s.document_id=d.id AND s.tenant_id=$1 AND s.company_id=$2 WHERE l.tenant_id=$1 AND l.company_id=$2 AND s.order_id=$3 AND d.status<>'discarded' AND d.id<>COALESCE($4::bigint,0) ORDER BY l.id"),
            &[&tenant, &company, &order, &except],
        )
        .await?
        .iter()
        .map(Part::of)
        .collect();
    Ok(Whole::new("sales_order", &whole, &taken, None))
}

/// An order line as the invoice line it becomes, its amount and tax worked
/// out from its quantity, price and rate.
fn ordered(line: &Value, codes: &[Value], places: Places) -> Option<Part> {
    let decimal = |key: &str| line[key].as_str()?.parse::<Decimal>().ok();
    let (quantity, unit_price, rate) = (
        decimal("quantity")?,
        decimal("unit_price")?,
        decimal("tax_rate")?,
    );
    let price_includes_tax = line["price_includes_tax"].as_bool().unwrap_or(false);
    let tax_code_id = orders::resolve_event_tax_code(
        codes,
        line["tax_code"].as_str(),
        line["tax_rate"].as_str()?,
        "order",
    )
    .ok()?;
    let (amount, tax) = if price_includes_tax {
        let effective_rate = if tax_code_id.is_some() {
            rate
        } else {
            Decimal::ZERO
        };
        let gross = places.line(quantity, unit_price)?;
        let (net, tax_dec) = places.tax_inclusive(gross, effective_rate)?;
        (
            net,
            if tax_code_id.is_some() {
                tax_dec
            } else {
                Decimal::ZERO
            },
        )
    } else {
        let amount = places.line(quantity, unit_price)?;
        (
            amount,
            if tax_code_id.is_some() {
                places.tax(amount, rate)?
            } else {
                Decimal::ZERO
            },
        )
    };
    Some(Part {
        description: line["description"].as_str()?.to_owned(),
        unit_price,
        price_includes_tax,
        tax_code_id,
        quantity,
        amount,
        tax,
    })
}

/// The whole a saved document takes part of: a draft credit note's invoice or
/// a draft delivery invoice's order, or for an issued invoice the invoice
/// itself, as its next credit note will find it.
pub(crate) async fn of_document(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: &crate::Document,
) -> Result<Option<Whole>> {
    let places =
        Places::new(u32::try_from(document.currency_minor_units).map_err(|_| Error::Internal)?);
    match (document.kind.as_str(), document.status.as_str()) {
        ("invoice", "issued") => of_invoice(client, tenant, company, document.id, None)
            .await
            .map(Some),
        ("credit_note", "draft") => match document.credited_document_id {
            Some(invoice) => of_invoice(client, tenant, company, invoice, Some(document.id))
                .await
                .map(Some),
            None => Ok(None),
        },
        ("invoice", "draft") => match &document.sales_delivery {
            Some(delivery) => of_order(
                client,
                tenant,
                company,
                delivery.order_id,
                Some(document.id),
                places,
            )
            .await
            .map(Some),
            None => Ok(None),
        },
        _ => Ok(None),
    }
}
