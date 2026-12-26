//! What a supplier's orders still leave to bill, read from Payables' own copy
//! of the order source. A person's bill form and an agent both choose an order
//! line here, so a typed bill is matched as any other (`matching`).
use crate::matching::allowance;
use crate::*;
use serde_json::{json, Value};

/// Where one order line stands with the bills recorded so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Billing {
    /// Goods are received and not billed.
    ToBill,
    /// What is left has not been received.
    NotReceived,
    /// Nothing is left: bills take all of it, or its order closed short.
    Billed,
    /// An amendment replaced the line.
    Superseded,
    /// The order's status takes no bill.
    OrderNotOpen,
}

/// One order line a bill line may name, with the order's own facts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BillableLine {
    pub order_line_id: i64,
    pub order_id: i64,
    pub order_number: Option<i64>,
    pub line_number: Option<i32>,
    pub description: Option<String>,
    pub unit: Option<String>,
    pub currency_code: String,
    pub unit_price: Decimal,
    pub ordered_quantity: Decimal,
    pub received_quantity: Decimal,
    /// Billed before the order was entered, plus posted bills less debit notes.
    pub billed_quantity: Decimal,
    pub price_carry: Decimal,
    /// On bills recorded and not posted yet.
    pub waiting_quantity: Decimal,
    pub billing: Billing,
    /// What `billing` leaves to put on a bill.
    pub quantity_left: Decimal,
    /// The most a bill may take now without being held, tolerance included.
    pub quantity_without_hold: Decimal,
    /// The unit prices, tolerance included, a bill may ask without being held.
    pub lowest_unit_price: Decimal,
    pub highest_unit_price: Decimal,
    /// Whether the order is known to be this supplier's.
    pub supplier_known: bool,
    /// How many lines of the order are to bill, and how many not received.
    pub order_lines_to_bill: i64,
    pub order_lines_not_received: i64,
}

impl BillableLine {
    /// "PO #7", as the order's own page names it.
    pub(crate) fn order(&self) -> String {
        self.order_number
            .map_or_else(|| "Purchase order".into(), |n| format!("PO #{n}"))
    }
    /// "PO #7 line 2", or the order alone before a receipt numbers its lines.
    pub(crate) fn reference(&self) -> String {
        match self.line_number {
            Some(line) => format!("{} line {line}", self.order()),
            None => self.order(),
        }
    }
}

struct Query {
    vendor: Option<i64>,
    order: Option<i64>,
    lines: Option<Vec<i64>>,
    /// A draft being corrected: what it names is not counted as waiting.
    except: Option<i64>,
    words: Vec<String>,
    page: i64,
    page_size: i64,
}

pub(crate) fn schema_props() -> Value {
    let id = json!({"type":"integer","minimum":1});
    json!({
        "vendor_id": {"type":"integer","minimum":1,"description":"Only orders verified for this supplier."},
        "order_id": id,
        "order_line_ids": {"type":"array","items":id,"description":"These lines whatever their order's status, instead of the open ones."},
        "except_document_id": {"type":"integer","minimum":1,"description":"A draft you are about to replace: its own quantities are not counted as waiting."},
        "search": {"type":"string","maxLength":255,"description":"Every word must match the order number or the line's description."},
        "page": {"type":"integer","minimum":1},
        "page_size": {"type":"integer","minimum":1,"maximum":100}
    })
}

/// The page of lines the input asks for. Callers authorize first.
pub(crate) async fn list(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    available: bool,
    v: &Value,
) -> Result<Value> {
    if !available {
        return Ok(json!({"available": false, "records": [], "next_page": null}));
    }
    let query = Query {
        vendor: v["vendor_id"].as_i64(),
        order: v["order_id"].as_i64(),
        lines: v["order_line_ids"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect()),
        except: v["except_document_id"].as_i64(),
        words: v["search"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_lowercase)
            .collect(),
        page: v["page"].as_i64().unwrap_or(1),
        page_size: v["page_size"].as_i64().unwrap_or(100),
    };
    let mut records = read(c, tenant, company, &query).await?;
    let more = records.len() as i64 > query.page_size;
    records.truncate(query.page_size as usize);
    Ok(json!({
        "available": true,
        "records": records,
        "next_page": more.then_some(query.page + 1),
    }))
}

/// One row more than the page, so the caller knows whether another follows.
async fn read(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    q: &Query,
) -> Result<Vec<BillableLine>> {
    let settings = store::settings(c, tenant, company).await?.map(|(_, s)| s);
    let (quantity_tolerance, price_tolerance) =
        settings.map_or((None, None), |s| (s.quantity_tolerance, s.price_tolerance));
    // `billed` is `matching::billed_quantities` for every line at once.
    let rows = c
        .query(
            "WITH copied AS (
                SELECT l.order_line_id,l.order_id,l.order_number,l.line_number,l.description,l.unit,
                    l.currency_code,l.unit_price,l.quantity,l.order_status,
                    l.superseded_by_amendment_id IS NOT NULL AS superseded,
                    GREATEST(l.received_quantity,0) AS received,
                    l.already_billed_quantity+COALESCE(b.posted,0) AS billed,
                    COALESCE(b.waiting,0) AS waiting,
                    COALESCE(b.price_carry,0) AS price_carry,
                    owner.vendor_id IS NOT NULL AS known
                FROM finance_payables_order_lines l
                JOIN finance_payables_order_owners owner
                  ON owner.tenant_id=l.tenant_id AND owner.company_id=l.company_id
                 AND owner.order_line_id=l.order_line_id
                LEFT JOIN LATERAL (
                    SELECT sum(CASE WHEN d.document_type='bill' THEN x.quantity ELSE -x.quantity END)
                            FILTER (WHERE d.status='posted') AS posted,
                        sum((CASE WHEN d.document_type='bill' THEN 1 ELSE -1 END)
                            * (x.quantity * l.unit_price - x.amount))
                            FILTER (WHERE d.status='posted' AND d.currency_code=l.currency_code) AS price_carry,
                        sum(x.quantity) FILTER (WHERE d.document_type='bill'
                            AND d.status IN ('draft','approved','held') AND d.id IS DISTINCT FROM $6) AS waiting
                    FROM finance_payables_document_lines x
                    JOIN finance_payables_documents d ON d.id=x.document_id AND d.tenant_id=x.tenant_id
                    WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.order_line_id=l.order_line_id
                ) b ON true
                WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.order_event_key IS NOT NULL
                  AND ($3::bigint IS NULL OR owner.vendor_id=$3)
                  AND ($4::bigint IS NULL OR l.order_id=$4)
                  AND CASE WHEN $5::bigint[] IS NULL
                      THEN l.superseded_by_amendment_id IS NULL AND l.order_status=ANY($7)
                      ELSE l.order_line_id=ANY($5) END
             ), stood AS (
                SELECT *, LEAST(received,quantity)-billed-waiting AS receivable,
                    quantity-billed-waiting AS orderable,
                    CASE WHEN LEAST(received,quantity)-billed-waiting>0 THEN 0
                         -- A closed order receives nothing more.
                         WHEN quantity-billed-waiting>0 AND order_status<>'closed' THEN 1
                         ELSE 2 END AS stage
                FROM copied
             ), counted AS (
                SELECT *, count(*) FILTER (WHERE stage=0) OVER (PARTITION BY order_id) AS to_bill,
                    count(*) FILTER (WHERE stage=1) OVER (PARTITION BY order_id) AS not_received
                FROM stood
                WHERE $5::bigint[] IS NOT NULL
                   OR NOT (order_status='closed' AND received=0 AND billed=0 AND waiting=0)
             )
             SELECT order_line_id,order_id,order_number,line_number,description,unit,currency_code,
                unit_price,quantity,received,billed,waiting,known,stage,
                GREATEST(CASE stage WHEN 0 THEN receivable WHEN 1 THEN orderable ELSE 0 END,0),
                to_bill,not_received,superseded,order_status,price_carry
             FROM counted
             WHERE NOT EXISTS (
                SELECT 1 FROM unnest($8::text[]) word
                WHERE position(word IN lower(concat_ws(' ','order po #'||order_number,description)))=0)
             ORDER BY known DESC,
                COALESCE(order_number::text=ANY(SELECT ltrim(word,'#') FROM unnest($8::text[]) word),false) DESC,
                stage,order_number DESC NULLS LAST,order_id DESC,line_number NULLS LAST,order_line_id
             LIMIT $9 OFFSET $10",
            &[
                &tenant,
                &company,
                &q.vendor,
                &q.order,
                &q.lines,
                &q.except,
                &matching::OPEN_ORDER_STATUSES.as_slice(),
                &q.words,
                &(q.page_size + 1),
                &((q.page - 1) * q.page_size),
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let figure = |at: usize| r.get::<_, Decimal>(at).normalize();
            let (price, ordered, received, billed) = (figure(7), figure(8), figure(9), figure(10));
            let price_allowance = allowance(&price_tolerance, price);
            let closed = matching::closed_to_billing(r.get(17), r.get(18));
            let without_hold =
                ordered.min(received) + allowance(&quantity_tolerance, ordered) - billed;
            BillableLine {
                order_line_id: r.get(0),
                order_id: r.get(1),
                order_number: r.get(2),
                line_number: r.get(3),
                description: r.get(4),
                unit: r.get(5),
                currency_code: r.get(6),
                unit_price: price,
                ordered_quantity: ordered,
                received_quantity: received,
                billed_quantity: billed,
                price_carry: figure(19),
                waiting_quantity: figure(11),
                billing: closed.unwrap_or_else(|| match r.get::<_, i32>(13) {
                    0 => Billing::ToBill,
                    1 => Billing::NotReceived,
                    _ => Billing::Billed,
                }),
                quantity_left: closed.map_or_else(|| figure(14), |_| Decimal::ZERO),
                quantity_without_hold: closed.map_or_else(
                    || without_hold.max(Decimal::ZERO).normalize(),
                    |_| Decimal::ZERO,
                ),
                lowest_unit_price: (price - price_allowance).normalize(),
                highest_unit_price: (price + price_allowance).normalize(),
                supplier_known: r.get(12),
                order_lines_to_bill: r.get(15),
                order_lines_not_received: r.get(16),
            }
        })
        .collect())
}
