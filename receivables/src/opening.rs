//! Conversion residuals use Receivables' settlement records without issuing a
//! new supply or posting the source control balance again.
use crate::opening_operations::Conversion;
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Change;
use bilibi_database::Db;
use bilibi_finance_ledger::subledger::{
    self, Classified, Control, OpeningDesk, Prepared, Reconciliation, Register, Reviewed, Source,
    Subledger,
};
use bilibi_finance_ledger::{Money, OpeningContext, PartyLinks};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) static REGISTER: Subledger = Subledger {
    module: MODULE,
    tables: "finance_receivables",
    audit: "finance.receivables",
    reviews: "finance.receivables_reviews",
    control: Some(Control::Receivables),
    already_imported: "opening invoices have already been imported; the same source reference and exact CSV are required for a retry",
    other_instructions: "already identifies different correction instructions or opening account classifications",
    mixed_headers: "all staged batches for a source reference must share the same CSV header",
};

pub(super) const HEADER: &[&str] = &[
    "source_id",
    "customer_code",
    "document_reference",
    "document_date",
    "due_date",
    "original_total",
    "outstanding",
    "control_account_code",
    "party_kind",
    "item_kind",
    "source_kind",
    "source_system",
    "currency_code",
    "source_tax_facts",
];
pub(super) const FX_HEADER: &[&str] = &[
    "source_id",
    "customer_code",
    "document_reference",
    "document_date",
    "due_date",
    "original_total",
    "outstanding",
    "control_account_code",
    "party_kind",
    "item_kind",
    "source_kind",
    "source_system",
    "currency_code",
    "source_tax_facts",
    "exchange_rate",
    "functional_outstanding",
];
pub(super) fn valid_header(row: &[String]) -> bool {
    let cols: Vec<&str> = row.iter().map(String::as_str).collect();
    cols == HEADER || cols == FX_HEADER
}
const BATCH: store::Table = store::Table {
    name: "finance_receivables_opening_batches",
    kind: "finance.receivables.opening_batch",
    columns: &[
        "source_reference",
        "source_csv",
        "currency_code",
        "conversion_date",
        "entry_id",
        "entry_number",
        "series_id",
        "recorded_by_user_id",
        "recorded_by_impersonator_id",
    ],
    timestamps: false,
};
const ITEM: store::Table = store::Table {
    name: "finance_receivables_opening_items",
    kind: "finance.receivables.opening_item",
    columns: &[
        "batch_id",
        "source_id",
        "document_id",
        "currency_code",
        "currency_minor_units",
        "functional_currency_code",
        "exchange_rate",
        "transaction_original_total",
        "transaction_outstanding",
        "functional_original_total",
        "functional_outstanding",
        "source_facts",
    ],
    timestamps: false,
};

/// A register numbers its invoices in one series of its own.
pub(super) struct Records {
    series: Value,
    rows: Vec<Value>,
}

impl OpeningDesk for Conversion<'_> {
    const PAGE: &'static str = "/finance/receivables/invoices?source=opening";
    type Records = Records;

    async fn authorize_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
    ) -> Result<()> {
        self.join(c, s, company, ISSUE).await
    }

    async fn opening_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_on(c, s, company, VIEW).await?;
        let mut context = REGISTER.context(&self.ledger, c, s, company, input).await?;
        context["header"] = json!(HEADER);
        context["fx_header"] = json!(FX_HEADER);
        Ok(context)
    }

    async fn prepare_opening_stage(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_opening(c, s, company).await?;
        Ok(REGISTER
            .review_classified_stage(&self.ledger, c, s, company, input, valid_header)
            .await?)
    }

    async fn prepare_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Prepared<Records>> {
        self.authorize_opening(c, s, company).await?;
        let context = self.ledger.opening_context_on(c, s, company).await?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let source = Source::read(input, &book)?;
        let series_id = input["series_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| invalid("series_id", "select an invoice series"))?;
        let series = store::find(c, store::SERIES, s.tenant(), company, Some(series_id))
            .await?
            .ok_or(ReceivableError::SeriesNotFound)?;
        let classifications = subledger::classifications(input)?;
        let same_series = |batch: &Value| batch["series_id"] == series_id;
        if let Some(batch) = REGISTER
            .retried(c, s, company, &source, input, same_series, |_| true)
            .await?
        {
            return Ok(Prepared::Recorded(batch));
        }
        if series["kind"] != "invoice" || series["active"] != true {
            return Err(invalid(
                "series_id",
                "must be an active invoice series; use a dedicated opening series",
            ));
        }
        let replacement = REGISTER.replacement(c, s, company, input).await?;
        if let Some(id) = replacement.as_ref().and_then(|batch| batch["id"].as_i64()) {
            self.opening_dependents(c, s, company, id).await?;
        }
        let parsed = subledger::csv_rows(source.csv)?;
        let header_cols: Vec<&str> = parsed
            .first()
            .map(|r| r.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let is_fx_header = header_cols == FX_HEADER;
        let expected_cols = if is_fx_header {
            FX_HEADER.len()
        } else {
            HEADER.len()
        };
        if (!is_fx_header && header_cols != HEADER) || !source.fits(input, parsed.len()) {
            return Err(invalid(
                "csv",
                format!(
                    "requires header {} (or {}) and 1 to 500 rows directly, or up to 10000 rows from staged batches",
                    HEADER.join(","),
                    FX_HEADER.join(",")
                ),
            ));
        }
        let setup = store::find(c, store::SETUPS, s.tenant(), company, None)
            .await?
            .ok_or(ReceivableError::NotConfigured)?;
        let control = setup["receivable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let chart = self.ledger.list_accounts_on(c, s, company).await?;
        if !chart.iter().any(|a| a.id == control && a.postable()) {
            return Err(invalid(
                "csv",
                "the receivables control account must be active and postable",
            ));
        }
        let classified = Classified::check(
            Control::Receivables,
            &classifications,
            &context,
            &chart,
            &book,
        )?;
        classified.check_configured(Control::Receivables, control, &context)?;
        let requested: std::collections::HashSet<String> = parsed
            .iter()
            .skip(1)
            .filter_map(|row| row.get(1).map(|v| v.trim().to_owned()))
            .collect();
        let identities = PartyLinks::new(&self.parties)
            .by_codes(c, s, &requested)
            .await?;
        let kinds: Vec<&str> = identities.iter().map(|i| i.record_kind()).collect();
        let ids: Vec<String> = identities
            .iter()
            .map(|i| i.record_id().to_string())
            .collect();
        let by_party: std::collections::HashMap<_, _> = kinds
            .iter()
            .zip(&ids)
            .zip(&identities)
            .map(|((kind, id), identity)| (((*kind).to_owned(), id.clone()), identity))
            .collect();
        let mut customers = std::collections::HashMap::new();
        for row in c
            .query(
                "SELECT id, record_kind, record_id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 AND active AND (record_kind, record_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))",
                &[&s.tenant(), &company, &kinds, &ids],
            )
            .await?
        {
            let (id, kind, record): (i64, String, String) = (row.get(0), row.get(1), row.get(2));
            if let Some(party) = by_party.get(&(kind.clone(), record)) {
                customers.insert(
                    (kind, party.code.clone()),
                    json!({"id":id,"code":party.code,"name":party.name,"record_kind":party.record_kind(),"record_id":party.record_id()}),
                );
            }
        }
        let has_catalog = self.currencies.is_installed(c.sql_client().await?).await?;
        let mut currency_cache: std::collections::HashMap<String, crate::fx::ResolvedCurrency> =
            std::collections::HashMap::new();
        let mut seen = BTreeSet::new();
        let mut documents = BTreeSet::new();
        let mut rows = vec![];
        let mut register = Register::default();
        for (index, row) in parsed.into_iter().enumerate().skip(1) {
            let fail = |text: &str| invalid("csv", format!("row {}: {text}", index + 1));
            if row.len() != expected_cols {
                return Err(fail("has the wrong number of columns"));
            }
            let row: Vec<_> = row.iter().map(|v| v.trim()).collect();
            if row[0].is_empty() || row[0].chars().count() > 200 || !seen.insert(row[0].to_owned())
            {
                return Err(fail(
                    "source_id must be unique and contain 1 to 200 characters",
                ));
            }
            if row[2].is_empty() || row[2].chars().count() > 100 {
                return Err(fail("document_reference must contain 1 to 100 characters"));
            }
            if !["company", "person"].contains(&row[8]) {
                return Err(fail("party_kind must be company or person"));
            }
            if row[1].is_empty() {
                return Err(fail("customer_code is required"));
            }
            let customer = customers.get(&(row[8].to_owned(),row[1].to_owned())).ok_or_else(|| {
                fail("customer_code and party_kind must identify an active Core-linked customer in the current company")
            })?;
            let customer_id = customer["id"].as_i64().ok_or(Error::Internal)?;
            let customer_name = customer["name"].as_str().ok_or(Error::Internal)?;
            if !documents.insert((customer_id, row[2].to_owned())) {
                return Err(fail("the customer document reference is duplicated"));
            }
            let date: jiff::civil::Date = row[3]
                .parse()
                .map_err(|_| fail("document_date must be YYYY-MM-DD"))?;
            let is_credit = row[9] == "customer_credit";
            if !["invoice", "customer_credit"].contains(&row[9]) {
                return Err(fail("item_kind must be invoice or customer_credit"));
            }
            let source_kind = row[10];
            if (!is_credit && source_kind != "invoice")
                || (is_credit && !["credit_note", "receipt"].contains(&source_kind))
            {
                return Err(fail("source_kind does not match the item kind"));
            }
            if row[11].is_empty() || row[11].chars().count() > 200 {
                return Err(fail("source_system must contain 1 to 200 characters"));
            }
            if row[12].is_empty() {
                return Err(fail("currency_code is required"));
            }
            let norm_code = bilibi_currency::normalize(row[12]).ok_or_else(|| {
                fail("currency_code must be a three-letter ISO 4217 currency code")
            })?;
            let resolved_currency = if norm_code == book.currency_code {
                crate::fx::ResolvedCurrency {
                    code: book.currency_code.clone(),
                    minor_units: book.minor_units,
                }
            } else if let Some(cached) = currency_cache.get(&norm_code) {
                cached.clone()
            } else {
                let resolved = self
                    .resolve_foreign_currency_code(c, s, &norm_code, "csv", false, has_catalog)
                    .await
                    .map_err(|e| match e {
                        ReceivableError::Invalid(fields) => {
                            fail(&format!("currency_code {}", fields[0].message))
                        }
                        other => other,
                    })?;
                currency_cache.insert(norm_code, resolved.clone());
                resolved
            };
            let is_book = resolved_currency.code == book.currency_code;
            if !is_book && !is_fx_header {
                return Err(fail(
                    "foreign currency_code requires the exchange_rate and functional_outstanding CSV columns",
                ));
            }
            let txn_units = resolved_currency.minor_units;
            let due = subledger::due_date(row[4], is_credit, date, context.entry.entry_date)
                .map_err(fail)?;
            let original = Money::parse(row[5], txn_units).map_err(|_| {
                if is_book {
                    fail("original_total must be a book-precision amount")
                } else {
                    fail(&format!(
                        "original_total must be a {}-precision amount",
                        resolved_currency.code
                    ))
                }
            })?;
            let residual = Money::parse(row[6], txn_units).map_err(|_| {
                if is_book {
                    fail("outstanding must be a book-precision amount")
                } else {
                    fail(&format!(
                        "outstanding must be a {}-precision amount",
                        resolved_currency.code
                    ))
                }
            })?;
            if !original.is_positive() || !residual.is_positive() || residual > original {
                return Err(fail(
                    "outstanding must be positive and no greater than original_total",
                ));
            }
            let (rate, func_original, func_residual) = if is_book {
                if is_fx_header {
                    if !row[14].is_empty() {
                        let parsed_rate =
                            crate::fx::parse_exchange_rate(Some(&json!(row[14])), "csv")
                                .map_err(|_| {
                                    fail("exchange_rate must be 1 when currency_code matches the book currency")
                                })?;
                        if parsed_rate != Some(Decimal::ONE) {
                            return Err(fail(
                                "exchange_rate must be 1 when currency_code matches the book currency",
                            ));
                        }
                    }
                    if !row[15].is_empty() {
                        let supplied = Money::parse(row[15], book.minor_units).map_err(|_| {
                            fail("functional_outstanding must be a book-precision amount")
                        })?;
                        if supplied != residual {
                            return Err(fail(
                                "functional_outstanding must equal outstanding when currency_code matches the book currency",
                            ));
                        }
                    }
                }
                (Decimal::ONE, original, residual)
            } else {
                if row[14].is_empty() {
                    return Err(fail("exchange_rate is required for a foreign currency row"));
                }
                let rate = crate::fx::parse_exchange_rate(Some(&json!(row[14])), "csv")
                    .map_err(|_| {
                        fail(
                            "exchange_rate must be greater than zero with at most 12 decimal places",
                        )
                    })?
                    .ok_or_else(|| fail("exchange_rate is required for a foreign currency row"))?;
                let expected_func_residual = crate::fx::convert_positive(
                    residual,
                    rate,
                    book.minor_units,
                    "csv",
                )
                .map_err(|_| {
                    fail("outstanding converts to zero or exceeds precision at exchange_rate")
                })?;
                if row[15].is_empty() {
                    return Err(fail(
                        "functional_outstanding is required for a foreign currency row",
                    ));
                }
                let supplied = Money::parse(row[15], book.minor_units).map_err(|_| {
                    fail("functional_outstanding must be a positive book-precision amount")
                })?;
                if !supplied.is_positive() {
                    return Err(fail(
                        "functional_outstanding must be a positive book-precision amount",
                    ));
                }
                let tolerance = Decimal::new(1, u32::from(book.minor_units.get()));
                if (supplied - expected_func_residual).abs().amount() > tolerance {
                    return Err(fail(&format!(
                        "functional_outstanding ({}) must be within one book minor unit of outstanding converted at exchange_rate ({})",
                        supplied.display(book.minor_units),
                        expected_func_residual.display(book.minor_units)
                    )));
                }
                let expected_func_original = crate::fx::convert_positive(
                    original,
                    rate,
                    book.minor_units,
                    "csv",
                )
                .map_err(|_| {
                    fail("original_total converts to zero or exceeds precision at exchange_rate")
                })?;
                let func_original = if supplied > expected_func_original {
                    supplied
                } else {
                    expected_func_original
                };
                (rate, func_original, supplied)
            };
            let tax_facts = subledger::source_tax_facts(row[13], original, txn_units, is_book)
                .map_err(|message| fail(&message))?;
            let account = chart
                .iter()
                .find(|a| a.code == row[7] && classified.controls.contains(&a.id))
                .ok_or_else(|| {
                    fail("control_account_code must identify an account classified as a receivables control")
                })?;
            register
                .add(account.id, func_residual, is_credit, book.minor_units)
                .map_err(|e| fail(&e))?;
            rows.push(json!({"item_kind":row[9],"source_kind":source_kind,"source_system":row[11],"currency_code":resolved_currency.code,"currency_minor_units":i16::from(txn_units.get()),"functional_currency_code":book.currency_code,"exchange_rate":rate,"source_tax_facts":tax_facts,"source_id":row[0],"customer_id":customer_id,"customer_code":row[1],"party_kind":row[8],"customer_name":customer_name,"customer":customer,"document_reference":row[2],"document_date":date.to_string(),"due_date":if is_credit && row[4].is_empty() { Value::Null } else { json!(due.to_string()) },"original_total":original,"outstanding":residual,"functional_original_total":func_original,"functional_outstanding":func_residual,"settled_before_conversion":original-residual,"account_id":account.id,"account_code":account.code}));
        }
        let reconciliation = register.tie_out(
            Control::Receivables,
            &classified.controls,
            &chart,
            &context,
            book.minor_units,
        )?;
        let account_ids: Vec<i64> = classified.controls.iter().copied().collect();
        if c.query_opt(
            "SELECT 1 FROM finance_receivables_payments WHERE tenant_id=$1 AND company_id=$2 AND deposit_account_id=ANY($3::bigint[]) \
             UNION ALL \
             SELECT 1 FROM finance_receivables_prepayments WHERE tenant_id=$1 AND company_id=$2 AND deposit_account_id=ANY($3::bigint[]) \
             LIMIT 1",
            &[&s.tenant(), &company, &account_ids],
        )
        .await?
        .is_some()
        {
            return Err(invalid(
                "csv",
                "an account used for receipt or customer deposits cannot be a receivables control",
            ));
        }
        let parties: Vec<i64> = rows
            .iter()
            .filter_map(|r| r["customer_id"].as_i64())
            .collect();
        let references: Vec<&str> = rows
            .iter()
            .filter_map(|r| r["document_reference"].as_str())
            .collect();
        if c.query_opt("SELECT d.id FROM unnest($3::bigint[],$4::text[]) u(party,reference) JOIN finance_receivables_documents d ON d.tenant_id=$1 AND d.company_id=$2 AND d.customer_id=u.party AND d.status='issued' LEFT JOIN finance_receivables_opening_items i ON i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id WHERE (d.document_reference=u.reference OR i.source_facts->>'document_reference'=u.reference) AND (i.id IS NULL OR (i.batch_id<>COALESCE($5::bigint,0) AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=i.batch_id))) LIMIT 1",&[&s.tenant(),&company,&parties,&references,&input["replaces_batch_id"].as_i64()]).await?.is_some() {return Err(invalid("csv","a customer source document is already recorded"));}
        REGISTER
            .refuse_reused_rows(c, s, company, &rows, input)
            .await?;
        if replacement.is_none() && c.query_opt("SELECT id FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND status='issued' AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=finance_receivables_documents.id) LIMIT 1",&[&s.tenant(),&company]).await?.is_some() {return Err(invalid("csv","import opening invoices before issuing ordinary invoices"));}
        let balances = register.ledger_balances(Control::Receivables);
        let replaced = REGISTER
            .replaced_controls(c, s, company, replacement.as_ref(), &balances)
            .await?;
        let approval = REGISTER.approval(c, s, company, &context, input).await?;
        let approval = self
            .ledger
            .preview_approval_on(c, s, company, &approval)
            .await?;
        let review = Reviewed {
            source: &source,
            book: &book,
            opening: &context,
            input,
            approval,
        }
        .review(json!({"opening_account_classifications":classifications,"classified_opening_accounts":classified.accounts,"rows":rows,"reconciliation":reconciliation}));
        Ok(Prepared::New(Box::new(Reconciliation {
            review,
            opening: context,
            records: Records { series, rows },
            balances,
            replaced,
        })))
    }

    async fn record_opening(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
        opening: &OpeningContext,
        records: Records,
    ) -> Result<Value> {
        let Records { series, rows } = records;
        let distinct_currencies: BTreeSet<String> = rows
            .iter()
            .filter_map(|r| r["currency_code"].as_str().map(str::to_owned))
            .collect();
        for code in &distinct_currencies {
            self.mark_currency_used(tx, s, code, &opening.entry.currency_code)
                .await?;
        }
        let tenant = s.tenant();
        let actor = s.user();
        let imp = s.impersonator().map(|p| p.user());
        let source = input["source_reference"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        let csv = input["csv"].clone();
        let entry = opening.entry.clone();
        tx.mutate(move |sql|Box::pin(async move {
            let mut changes=vec![];
            let batch=store::save(sql,BATCH,tenant,company,None,json!({"source_reference":source,"source_csv":csv,"currency_code":entry.currency_code,"conversion_date":entry.entry_date.to_string(),"entry_id":entry.id,"entry_number":entry.entry_number,"series_id":series["id"],"recorded_by_user_id":actor,"recorded_by_impersonator_id":imp}),&mut changes).await?;
            for facts in rows {
                let control = facts["account_id"].as_i64().ok_or(Error::Invalid)?;
                let total=&facts["outstanding"];
                let func_total=&facts["functional_outstanding"];
                let description = format!(
                    "Opening {} {}",
                    if facts["item_kind"] == "customer_credit" { "customer credit" } else { "invoice" },
                    facts["document_reference"].as_str().unwrap_or("")
                );
                let old=store::save(sql,store::DOCUMENTS,tenant,company,None,json!({"kind":if facts["item_kind"]=="customer_credit" {"opening_credit"} else {"invoice"},"status":"draft","series_id":series["id"],"customer_id":facts["customer_id"],"currency_code":facts["currency_code"],"currency_minor_units":facts["currency_minor_units"],"functional_currency_code":entry.currency_code,"exchange_rate":facts["exchange_rate"],"rate_type":null,"issue_date":facts["document_date"],"due_date":if facts["due_date"].is_null() { &facts["document_date"] } else { &facts["due_date"] },"description":description,"subtotal":total,"tax_total":"0","total":total,"functional_subtotal":func_total,"functional_tax_total":"0","functional_total":func_total}),&mut changes).await?;
                let id=old["id"].as_i64().ok_or(Error::Invalid)?;
                store::save(sql,store::LINES,tenant,company,None,json!({"document_id":id,"line_number":1,"description":"Opening outstanding balance; no new supply","quantity":"1","unit_price":total,"price_includes_tax":false,"amount":total,"account_id":control,"tax_amount":"0","tariff_code":""}),&mut changes).await?;
                let number:i64=sql.query_one("SELECT COALESCE(max(document_number),0)+1 FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND series_id=$3",&[&tenant,&company,&series["id"].as_i64().ok_or(Error::Invalid)?]).await?.get(0);
                let reference=format!("{}{:0width$}",series["prefix"].as_str().unwrap_or(""),number,width=series["number_width"].as_u64().unwrap_or(1) as usize);
                let name=facts["customer_name"].as_str().ok_or(Error::Invalid)?;
                let row=sql.query_one("UPDATE finance_receivables_documents d SET status='issued',document_number=$4,document_reference=$5,receivable_account_id=$6,party_name=$7,party_code=$12,issued_by_user_id=$8,issued_by_impersonator_id=$9,ledger_entry_id=$10,ledger_entry_number=$11 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(d)",&[&tenant,&company,&id,&number,&reference,&control,&name,&actor,&imp,&entry.id,&entry.entry_number,&facts["customer_code"].as_str().ok_or(Error::Invalid)?]).await?;
                let new:Value=row.get(0);changes.push(Change{kind:store::DOCUMENTS.kind.into(),id,old,new});
                store::save(sql,ITEM,tenant,company,None,json!({"batch_id":batch["id"],"source_id":facts["source_id"],"document_id":id,"currency_code":facts["currency_code"],"currency_minor_units":facts["currency_minor_units"],"functional_currency_code":entry.currency_code,"exchange_rate":facts["exchange_rate"],"transaction_original_total":facts["original_total"],"transaction_outstanding":facts["outstanding"],"functional_original_total":facts["functional_original_total"],"functional_outstanding":facts["functional_outstanding"],"source_facts":facts}),&mut changes).await?;
            }
            Ok((batch,changes))
        })).await.map_err(Into::into)
    }
}

impl Receivables {
    /// Retain one immutable source batch. An identical retry is a no-op.
    pub async fn stage_opening_import(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, ISSUE, "finance.receivables.opening.stage")
            .await?;
        let result = Conversion(self)
            .stage_opening_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    /// Import a complete, reconciled opening receivables register. No entry or
    /// tax lines are created. Identical retries return the retained batch.
    pub async fn import_opening_invoices(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, ISSUE, "finance.receivables.opening.import")
            .await?;
        let record = Conversion(self)
            .import_opening_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(record)
    }
    async fn opening_dependents(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch: i64,
    ) -> Result<()> {
        crate::settlements::CREDITS
            .refuse_settled(c, s, company, batch)
            .await?;
        if c.query_opt("SELECT i.id FROM finance_receivables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.batch_id=$3 AND (
 EXISTS(SELECT 1 FROM finance_receivables_allocations a JOIN finance_receivables_payments p ON p.id=a.payment_id AND p.tenant_id=$1 AND p.company_id=$2 WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_receivables_payment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.payment_id=p.id))
 OR EXISTS(SELECT 1 FROM finance_receivables_contra_settlements cs WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_receivables_contra_reversals cr WHERE cr.tenant_id=$1 AND cr.company_id=$2 AND cr.contra_settlement_id=cs.id))
 OR EXISTS(SELECT 1 FROM finance_receivables_prepayment_allocation_lines pal JOIN finance_receivables_prepayment_allocations pa ON pa.id=pal.allocation_id AND pa.tenant_id=$1 AND pa.company_id=$2 WHERE pal.tenant_id=$1 AND pal.company_id=$2 AND pal.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_receivables_prepayment_allocation_reversals par WHERE par.tenant_id=$1 AND par.company_id=$2 AND par.allocation_id=pa.id))
 OR EXISTS(SELECT 1 FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.credited_document_id=i.document_id AND d.status='issued')
 OR EXISTS(SELECT 1 FROM finance_receivables_write_offs w WHERE w.tenant_id=$1 AND w.company_id=$2 AND w.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_receivables_write_off_events e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.write_off_id=w.id AND e.event IN ('rejected','withdrawn','reversed')))) LIMIT 1",&[&s.tenant(),&company,&batch]).await?.is_some() {return Err(invalid("replaces_batch_id",subledger::DEPENDENTS));}
        Ok(())
    }
}

/// Refuse settlement before Bilibi owns processing, independently of the
/// original historical document date retained for aging.
pub(crate) async fn settlement_date(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    document: i64,
    date: jiff::civil::Date,
) -> Result<()> {
    Ok(REGISTER
        .check_settlement_date(c, s.tenant(), company, document, date, "document_id")
        .await?)
}
