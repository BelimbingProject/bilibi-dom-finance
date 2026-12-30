//! Bilimbi Receivables.Documents issuing and Payments: record and owned entry
//! commit together under the company's writable lock. Saved lines never change.
mod payments;
mod reversal;

use crate::{
    authorize, documents, invalid,
    store::{self, Table, CUSTOMERS, DOCUMENTS, SERIES, SETUPS, TAX_LINES},
    validation as v, Document, ReceivableError as R, Receivables, Result, ISSUE, MODULE, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_finance_attachments::{AttachmentError, Refresh};
use bilibi_finance_ledger::{
    Account, AccountType, EntryOwner, MinorUnits, Money, NewEntry, NewLine, PostOptions,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) use payments::PAYMENT_READ;
pub(super) use reversal::read_payment;

pub(super) struct PreparedIssue {
    pub before: Value,
    pub after: Value,
    pub tax_updates: Vec<(Value, Value)>,
    pub entry: NewEntry,
    pub options: PostOptions,
    pub facts: Value,
}

const ISSUED: Table = Table {
    columns: &[
        "status",
        "document_number",
        "document_reference",
        "receivable_account_id",
        "exchange_rate",
        "rate_type",
        "functional_subtotal",
        "functional_tax_total",
        "functional_total",
        "functional_settled_amount",
        "realized_fx_gain_loss",
        "issue_date",
        "due_date",
        "party_code",
        "party_name",
        "party_tax_identifier",
        "party_registration_identifier",
        "party_email",
        "party_phone",
        "party_line1",
        "party_line2",
        "party_line3",
        "party_locality",
        "party_postcode",
        "party_admin1_code",
        "party_country_iso",
        "print_facts",
        "issued_by_user_id",
        "issued_by_impersonator_id",
        "ledger_entry_id",
        "ledger_entry_number",
    ],
    ..DOCUMENTS
};

impl Receivables {
    /// Issue the saved draft as it stands; party/control are frozen now,
    /// whereas saved line/tax snapshots are never recalculated.
    pub async fn issue_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Document> {
        self.issue_document_with(db, scope, company, id, &json!({}))
            .await
    }

    pub async fn issue_document_with(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Document> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                ISSUE,
                "finance.receivables.issue_document",
            )
            .await?;
        let result = self
            .issue_document_on(&mut tx, scope, company, id, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn prepare_issue(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<PreparedIssue> {
        self.join(client, scope, company, ISSUE).await?;
        let tenant = scope.tenant();
        if client
            .query_opt(
                "SELECT 1 FROM finance_receivables_sales_orders WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 AND status='cancelled' \
                 UNION ALL \
                 SELECT 1 FROM finance_receivables_sales_deliveries sd \
                 JOIN finance_receivables_sales_orders o ON o.tenant_id=sd.tenant_id AND o.company_id=sd.company_id AND o.order_id=sd.order_id \
                 WHERE sd.tenant_id=$1 AND sd.company_id=$2 AND sd.document_id=$3 AND o.status='cancelled'",
                &[&tenant, &company, &id],
            )
            .await?
            .is_some()
        {
            return Err(invalid(
                "base",
                "The sales order was cancelled. Discard this draft or review the order before invoicing.",
            ));
        }
        let book = self.ledger.get_book_on(client, scope, company).await?;
        let setup = store::find(client, SETUPS, tenant, company, None)
            .await?
            .ok_or(R::NotConfigured)?;
        let chart = self.ledger.list_accounts_on(client, scope, company).await?;
        let draft = documents::read(client, tenant, company, id).await?;
        if draft.kind == "invoice" {
            crate::billing::check_issue(client, tenant, company, &draft).await?;
        }
        if draft.status != "draft" {
            return Err(R::NotADraft);
        }
        let old = store::find(client, DOCUMENTS, tenant, company, Some(id))
            .await?
            .ok_or(R::DocumentNotFound)?;
        let mut data = old.clone();
        let customer_row = store::find(client, CUSTOMERS, tenant, company, Some(draft.customer_id))
            .await?
            .ok_or(R::CustomerNotFound)?;
        let customer = self.customer(client, scope, customer_row.clone()).await?;
        let series = store::find(client, SERIES, tenant, company, Some(draft.series_id))
            .await?
            .ok_or(R::SeriesNotFound)?;
        let date: Date = match draft.issue_date.as_deref() {
            Some(text) => text
                .parse()
                .map_err(|_| invalid("issue_date", "is invalid"))?,
            None => {
                let today = self.today(client, scope, company).await?;
                if draft
                    .due_date
                    .as_deref()
                    .is_some_and(|due| due < today.to_string().as_str())
                {
                    return Err(invalid("due_date", "cannot be before the issue date"));
                }
                data["issue_date"] = json!(today.to_string());
                today
            }
        };
        if draft.kind == "invoice" {
            Self::invoiceable(&customer)?;
            if let Some(term_id) = draft.cash_discount_term_id {
                crate::cash_discounts::validate_active_term(
                    client,
                    tenant,
                    company,
                    term_id,
                    "cash_discount_term_id",
                )
                .await?;
            }
        }
        if series["active"] != true {
            return Err(invalid("series_id", "is inactive"));
        }
        if draft.lines.is_empty() {
            return Err(invalid("lines", "needs at least one line"));
        }
        if !draft.total.is_positive() {
            return Err(invalid("total", "must be greater than zero"));
        }
        let credit = draft.kind == "credit_note";
        if credit
            && draft
                .description
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
        {
            return Err(invalid(
                "description",
                "Enter the reason for this credit note.",
            ));
        }
        let mut credited = None;
        let control = if credit {
            let invoice = documents::read(
                client,
                tenant,
                company,
                draft.credited_document_id.ok_or(R::DocumentNotFound)?,
            )
            .await?;
            if invoice.currency_code != draft.currency_code {
                return Err(invalid(
                    "currency_code",
                    format!(
                        "must match the credited invoice's currency ({})",
                        invoice.currency_code
                    ),
                ));
            }
            if date.to_string() < invoice.issue_date.clone().ok_or(R::DocumentNotFound)? {
                return Err(invalid(
                    "issue_date",
                    "cannot be before the credited invoice's",
                ));
            }
            crate::write_offs::settlement_date(
                client,
                scope,
                company,
                invoice.id,
                date,
                "issue_date",
            )
            .await?;
            if crate::settlements::lowest(client, scope.tenant(), company, invoice.id, date).await?
                < draft.total
            {
                return Err(invalid(
                    "total",
                    "exceeds what the credited invoice still owes",
                ));
            }
            let control = invoice.receivable_account_id.ok_or(R::DocumentNotFound)?;
            credited = Some(invoice);
            control
        } else {
            setup["receivable_account_id"]
                .as_i64()
                .ok_or(Error::Internal)?
        };
        posting_account(&chart, control, AccountType::Asset, !credit)
            .map_err(|p| invalid("lines", format!("receivable account {p}")))?;
        if !credit && draft.due_date.is_none() {
            let due = crate::payment_terms::source_due_date(
                client,
                tenant,
                company,
                &data,
                &customer_row,
                date,
            )
            .await?;
            let days = i64::from(customer.payment_terms_days);
            data["due_date"] = json!(match due {
                Some(due) => due,
                None => crate::payment_terms::due_date(date, days)?,
            });
        }

        let parsed_rate =
            crate::fx::parse_exchange_rate(attrs.get("exchange_rate"), "exchange_rate")?;
        let parsed_rate_type = crate::fx::parse_rate_type(attrs.get("rate_type"), "rate_type")?;
        let (explicit_rate, explicit_rate_type) =
            if parsed_rate.is_some() || parsed_rate_type.is_some() {
                (parsed_rate, parsed_rate_type)
            } else if draft.currency_code == book.currency_code {
                (Some(Decimal::ONE), None)
            } else if draft.rate_type.is_none() && draft.exchange_rate.is_some() {
                (draft.exchange_rate, None)
            } else {
                (None, draft.rate_type.clone())
            };
        let posting_rate = self
            .resolve_posting_rate(
                client,
                scope,
                company,
                &draft.currency_code,
                &book.currency_code,
                explicit_rate,
                explicit_rate_type,
                date,
            )
            .await?;
        let rate = posting_rate.exchange_rate;
        let mut settlement_account_ids = if credit { vec![control] } else { vec![] };
        let mut undo = false;
        if let (Some(returned), Some(invoice)) = (&draft.sales_return, &credited) {
            if crate::counter::undo_return(
                client,
                tenant,
                company,
                returned.order_id,
                returned.return_id,
                invoice.id,
            )
            .await?
            {
                crate::counter::verify_credit(&draft, invoice)?;
                if invoice.exchange_rate != Some(rate) {
                    return Err(invalid(
                        "exchange_rate",
                        "Use the original invoice’s exchange rate.",
                    ));
                }
                // Only an exact Undo can settle retired revenue and tax accounts.
                settlement_account_ids.extend(invoice.lines.iter().map(|line| line.account_id));
                settlement_account_ids.extend(invoice.tax_lines.iter().map(|line| line.account_id));
                undo = true;
            }
        }
        for line in &draft.lines {
            posting_account(&chart, line.account_id, AccountType::Income, !undo)
                .map_err(|p| invalid("lines", format!("line {} account {p}", line.line_number)))?;
        }
        for line in &draft.tax_lines {
            posting_account(&chart, line.account_id, AccountType::Liability, !undo)
                .map_err(|p| invalid("lines", format!("tax code {} account {p}", line.tax_code)))?;
        }
        let is_book = draft.currency_code == book.currency_code;

        let mut tax_updates = Vec::new();
        let mut func_tax_sum = Money::ZERO;
        let mut print_doc = draft.clone();
        if !is_book && !draft.tax_lines.is_empty() {
            let existing_taxes = client
                .query(
                    "SELECT to_jsonb(t) FROM finance_receivables_document_tax_lines t WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 ORDER BY id",
                    &[&tenant, &company, &id],
                )
                .await?;
            for (idx, row) in existing_taxes.into_iter().enumerate() {
                let before_tax: Value = row.get(0);
                let taxable: Decimal = store::decode(before_tax["taxable_amount"].clone())?;
                let tax_amt: Decimal = store::decode(before_tax["tax_amount"].clone())?;
                let f_taxable = Money::convert(taxable, rate, book.minor_units)
                    .map_err(|e| invalid("exchange_rate", e.to_string()))?;
                let f_tax = Money::convert(tax_amt, rate, book.minor_units)
                    .map_err(|e| invalid("exchange_rate", e.to_string()))?;
                func_tax_sum = func_tax_sum + f_tax;
                if let Some(tl) = print_doc.tax_lines.get_mut(idx) {
                    tl.functional_taxable_amount = f_taxable;
                    tl.functional_tax_amount = f_tax;
                }
                let mut after_tax = before_tax.clone();
                after_tax["functional_taxable_amount"] = json!(f_taxable);
                after_tax["functional_tax_amount"] = json!(f_tax);
                if after_tax != before_tax {
                    tax_updates.push((before_tax, after_tax));
                }
            }
        }
        let (func_sub, func_tax, func_tot) = if is_book {
            (draft.subtotal, draft.tax_total, draft.total)
        } else {
            crate::fx::convert_document_totals(
                draft.subtotal,
                draft.total,
                func_tax_sum,
                rate,
                book.minor_units,
            )?
        };

        print_doc.exchange_rate = Some(rate);
        print_doc.rate_type = posting_rate.rate_type.clone();
        print_doc.functional_subtotal = func_sub;
        print_doc.functional_tax_total = func_tax;
        print_doc.functional_total = func_tot;

        let day = date.to_string().try_into().map_err(|_| Error::Internal)?;
        let party = self
            .frozen_party(client, scope, &customer.party, &day)
            .await?;
        data["print_facts"] = json!(
            self.prepare_print_snapshot(
                client,
                scope,
                company,
                crate::print_snapshot::PrintIssue {
                    date,
                    document: &print_doc,
                    original: credited.as_ref(),
                    configured: &setup["invoice_layout"],
                },
            )
            .await?
        );
        let (number, reference) = next_number(client, tenant, company, &series, false).await?;
        data["status"] = json!("issued");
        data["document_number"] = json!(number);
        data["document_reference"] = json!(reference);
        data["receivable_account_id"] = json!(control);
        data["exchange_rate"] = json!(rate);
        data["rate_type"] = json!(posting_rate.rate_type);
        data["functional_subtotal"] = json!(func_sub);
        data["functional_tax_total"] = json!(func_tax);
        data["functional_total"] = json!(func_tot);
        data["issued_by_user_id"] = json!(scope.user());
        data["issued_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        for (field, value) in party.as_object().into_iter().flatten() {
            data[field] = value.clone();
        }

        let mut lines = Vec::new();
        let mut fx_account_fact: Option<Account> = None;
        if credit {
            let inv = credited.as_ref().expect("credited invoice");
            let inv_rate = inv.exchange_rate.ok_or(Error::Internal)?;
            let rem_row = client
                .query_opt(
                    "SELECT finance_receivables_outstanding($1), finance_receivables_functional_outstanding($1)",
                    &[&inv.id],
                )
                .await?
                .ok_or(Error::Internal)?;
            let rem_txn: Decimal = rem_row.get(0);
            let rem_func: Decimal = rem_row.get(1);
            let ar_cleared = if is_book {
                draft.total
            } else {
                crate::fx::cleared_functional_amount(
                    draft.total,
                    rem_txn,
                    rem_func,
                    inv_rate,
                    book.minor_units,
                    "total",
                )?
            };
            let fx_diff = func_tot.amount() - ar_cleared.amount();
            let fx_resolved =
                crate::fx::resolve_fx_posting_account(&setup, &chart, fx_diff, book.minor_units)?;
            lines.extend(crate::fx::ar_control_lines(
                control,
                true,
                &draft.currency_code,
                &book.currency_code,
                inv_rate,
                draft.total,
                ar_cleared,
                book.minor_units,
            )?);
            crate::fx::build_revenue_tax_lines(
                &mut lines,
                &draft,
                true,
                is_book,
                rate,
                func_tot,
                book.minor_units,
            )?;
            if let Some((fx_acct_id, fx_money, is_gain)) = fx_resolved {
                fx_account_fact = chart.iter().find(|a| a.id == fx_acct_id).cloned();
                lines.push(if is_gain {
                    NewLine::credit(fx_acct_id, fx_money)
                } else {
                    NewLine::debit(fx_acct_id, fx_money)
                });
            }
            data["functional_settled_amount"] = json!(ar_cleared);
            data["realized_fx_gain_loss"] =
                json!(Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?);
        } else {
            data["functional_settled_amount"] = Value::Null;
            data["realized_fx_gain_loss"] = json!(Money::ZERO);
            lines.push(if is_book {
                NewLine::debit(control, draft.total)
            } else {
                NewLine::foreign_debit(
                    control,
                    &draft.currency_code,
                    rate,
                    draft.total.amount(),
                    func_tot,
                )
            });
            crate::fx::build_revenue_tax_lines(
                &mut lines,
                &draft,
                false,
                is_book,
                rate,
                func_tot,
                book.minor_units,
            )?;
        }

        let entry = NewEntry {
            entry_date: date,
            description: format!(
                "{} {reference} to {}",
                if credit { "Credit note" } else { "Invoice" },
                customer.name
            ),
            reference: Some(reference),
            lines,
        };
        let options = PostOptions {
            owner: Some(owner("document", id)),
            settlement_account_ids,
            allow_withdrawn_currencies: true,
            copied: false,
        };
        // Warn on a missing code, never on a deliberate zero-rate code.
        let mut untaxed = draft
            .lines
            .iter()
            .filter(|line| line.tax_code_id.is_none())
            .count();
        if credit || (untaxed == draft.lines.len() && client.query_opt(
            "SELECT 1 FROM finance_receivables_tax_codes WHERE tenant_id=$1 AND company_id=$2 AND active LIMIT 1",
            &[&tenant, &company],
        ).await?.is_none()) {
            untaxed = 0;
        }
        Ok(PreparedIssue {
            before: old,
            after: data,
            tax_updates,
            entry,
            options,
            facts: json!({
                "draft": draft,
                "lines_without_tax_warning": untaxed,
                "customer": customer,
                "party": customer.party,
                "series": series,
                "credited_invoice": credited,
                "effective_rate_id": posting_rate.effective_rate_id,
                "fx_account": fx_account_fact,
            }),
        })
    }

    /// Today where the company is.
    pub(super) async fn today(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
    ) -> Result<Date> {
        let company = bilibi_party_ids::OrganisationId::new(company).map_err(|_| Error::Invalid)?;
        Ok(bilibi_datetime::company_today(client, scope, Some(company)).await?)
    }

    pub(super) async fn issue_document_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Document> {
        let prepared = self
            .prepare_issue(tx.sql(), scope, company, id, attrs)
            .await?;
        self.issue_prepared_on(tx, scope, company, id, prepared)
            .await
    }

    /// Store the exact preparation bound by the transaction-local review fence.
    /// Re-reading Core facts here could freeze a concurrent, unreviewed change.
    pub(super) async fn issue_prepared_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        prepared: PreparedIssue,
    ) -> Result<Document> {
        self.join(tx.sql(), scope, company, ISSUE).await?;
        let PreparedIssue {
            before: old,
            after: mut data,
            tax_updates,
            entry,
            options,
            ..
        } = prepared;
        let tenant = scope.tenant();
        let entry = self
            .ledger
            .post_entry_in(tx, scope, company, &entry, &options)
            .await?;
        data["ledger_entry_id"] = json!(entry.id);
        data["ledger_entry_number"] = json!(entry.entry_number);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes: Vec<Change> = Vec::new();
                for (before_tax, after_tax) in tax_updates {
                    store::save(
                        sql,
                        TAX_LINES,
                        tenant,
                        company,
                        Some(before_tax),
                        after_tax,
                        &mut changes,
                    )
                    .await?;
                }
                let quote = if data["source_kind"] == "commerce/quotation" {
                    data["source_id"].as_i64()
                } else {
                    None
                };
                store::save(sql, ISSUED, tenant, company, Some(old), data, &mut changes).await?;
                if let Some(quote) = quote {
                    crate::billing::bind_issued_quote(
                        sql,
                        tenant,
                        company,
                        quote,
                        id,
                        &mut changes,
                    )
                    .await?;
                }
                Ok(((), changes))
            })
        })
        .await?;
        let refresh = match self
            .attachments
            .refresh_retention(tx, scope, company, "finance/receivables/document", id)
            .await
        {
            Ok(Refresh::Queued) => "queued",
            Ok(Refresh::None) => "none",
            Err(AttachmentError::Unauthorized) => "error: unauthorized",
            Err(error) => return Err(error.into()),
        };
        let mut result = documents::read(tx.sql(), tenant, company, id).await?;
        result.retention_refresh = Some(refresh.into());
        Ok(result)
    }

    /// Follow issued documents in posting order, for consumers such as e-invoice.
    pub async fn list_issued_documents(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        limit: Option<i64>,
        after_entry_number: Option<i64>,
    ) -> Result<Vec<Document>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        let limit = limit.unwrap_or(100);
        let after = after_entry_number.unwrap_or(0);
        if !(1..=500).contains(&limit) || after < 0 {
            return Err(R::InvalidOption);
        }
        client
            .query(
                &format!(
                    "{} AND d.status='issued' AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) AND d.ledger_entry_number>$3 ORDER BY d.ledger_entry_number LIMIT $4",
                    documents::READ
                ),
                &[&scope.tenant(), &company, &after, &limit],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }
}

pub(crate) fn owner(kind: &str, id: i64) -> EntryOwner {
    EntryOwner {
        module: MODULE.into(),
        record: format!("{kind}:{id}"),
    }
}

pub(crate) fn group(rows: impl IntoIterator<Item = (i64, Money)>) -> BTreeMap<i64, Money> {
    let mut totals = BTreeMap::new();
    for (id, amount) in rows {
        let total = totals.entry(id).or_insert(Money::ZERO);
        *total = *total + amount;
    }
    totals
}

pub(crate) fn posting_account(
    chart: &[Account],
    id: i64,
    kind: AccountType,
    active: bool,
) -> std::result::Result<(), String> {
    let account = chart
        .iter()
        .find(|a| a.id == id)
        .ok_or("is not a ledger account of this company")?;
    if account.is_group {
        return Err("is a ledger account group; choose an account under it".into());
    }
    if active && !account.active {
        return Err("is an inactive ledger account".into());
    }
    if account.account_type != kind {
        return Err(format!("must be a ledger {} account", kind.as_str()));
    }
    Ok(())
}

pub(crate) fn required_date(data: &mut Value, field: &str) -> Result<Date> {
    v::date(data, field)?;
    data[field]
        .as_str()
        .ok_or_else(|| invalid(field, "can't be blank"))?
        .parse()
        .map_err(|_| invalid(field, "is invalid"))
}

pub(crate) fn input_money(data: &mut Value, units: MinorUnits) -> Result<Money> {
    let decimal = v::decimal(
        data,
        "amount",
        true,
        Decimal::from(10_000_000_000_000_000_i64),
        units.get(),
    )?;
    let amount = Money::new(decimal, units).map_err(|e| invalid("amount", e.to_string()))?;
    data["amount"] = json!(amount);
    Ok(amount)
}

pub(super) async fn next_number(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    series: &Value,
    payment: bool,
) -> Result<(i64, String)> {
    let (table, column) = if payment {
        (payments::PAYMENTS.name, "payment_number")
    } else {
        (DOCUMENTS.name, "document_number")
    };
    let id = series["id"].as_i64().ok_or(Error::Internal)?;
    let number: i64 = client
        .query_opt(
            &format!(
                "SELECT COALESCE(max({column}),0)+1 FROM {table} WHERE tenant_id=$1 AND company_id=$2 AND series_id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(Error::Internal)?
        .get(0);
    let width = series["number_width"].as_u64().ok_or(Error::Internal)? as usize;
    Ok((
        number,
        format!(
            "{}{:0width$}",
            series["prefix"].as_str().ok_or(Error::Internal)?,
            number
        ),
    ))
}
