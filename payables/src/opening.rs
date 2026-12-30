//! Opening supplier residuals share Payables' settlement records without
//! recording purchases, tax or a second control-account posting.
use crate::opening_operations::Conversion;
use crate::*;
use bilibi_database::Change;
use bilibi_database::Db;
use bilibi_finance_ledger::subledger::{
    self, Classified, Control, OpeningDesk, Prepared, Reconciliation, Register, Reviewed, Source,
    Subledger,
};
use bilibi_finance_ledger::{OpeningContext, PartyLinks};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) static REGISTER: Subledger = Subledger {
    module: MODULE,
    tables: "finance_payables",
    audit: "finance.payables",
    reviews: "finance.payables_reviews",
    control: Some(Control::Payables),
    already_imported: "opening bills have already been imported; the same source reference and exact CSV are required for a retry",
    other_instructions: "already identifies different correction instructions or opening account classifications",
    mixed_headers: "all staged batches for one source_reference must use the same CSV header",
};

pub(super) const HEADER: &[&str] = &[
    "source_id",
    "vendor_code",
    "vendor_name",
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
    "vendor_code",
    "vendor_name",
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
pub(super) fn accepted_header(row: &[String]) -> Option<bool> {
    let cols: Vec<&str> = row.iter().map(String::as_str).collect();
    if cols == HEADER {
        Some(false)
    } else if cols == FX_HEADER {
        Some(true)
    } else {
        None
    }
}
// Vendor controls name vendor_id on ordinary bills; an import edits the CSV.
fn vendor_refusal(error: PayablesError, source: &str) -> PayablesError {
    let fields = match error {
        PayablesError::Invalid(fields) | PayablesError::Ledger(LedgerError::Invalid(fields)) => {
            fields
        }
        other => return other,
    };
    PayablesError::Invalid(
        fields
            .into_iter()
            .map(|field| FieldError::new("csv", format!("{source}: vendor_code {}", field.message)))
            .collect(),
    )
}

impl OpeningDesk for Conversion<'_> {
    const PAGE: &'static str = "/finance/payables/bills?source=opening";
    type Records = Vec<Value>;

    async fn authorize_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
    ) -> Result<()> {
        crate::agent_operations::authorize_on(c, s, company, POST_DOCUMENTS).await?;
        // An archived company stays readable, so the desk proof above admits
        // it; an import writes, so it holds the company lock and refuses an
        // archived one.
        let company_row=c.query_opt("SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",&[&s.tenant(),&company]).await?.ok_or(PayablesError::CompanyNotFound)?;
        if company_row.get::<_, String>(0) == "archived" {
            return Err(PayablesError::CompanyArchived);
        }
        Ok(())
    }

    async fn opening_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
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
            .review_classified_stage(&self.ledger, c, s, company, input, |row| {
                accepted_header(row).is_some()
            })
            .await?)
    }

    async fn prepare_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Prepared<Self::Records>> {
        self.authorize_opening(c, s, company).await?;
        let context = self.ledger.opening_context_on(c, s, company).await?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let source = Source::read(input, &book)?;
        let classifications = subledger::classifications(input)?;
        if let Some(batch) = REGISTER
            .retried(c, s, company, &source, input, |_| true, |_| true)
            .await?
        {
            return Ok(Prepared::Recorded(batch));
        }
        let replacement = REGISTER.replacement(c, s, company, input).await?;
        if let Some(id) = replacement.as_ref().and_then(|batch| batch["id"].as_i64()) {
            self.opening_dependents(c, s, company, id).await?;
        }
        let parsed = subledger::csv_rows(source.csv)?;
        let has_fx_cols = match parsed.first().and_then(|r| accepted_header(r)) {
            Some(fx) if source.fits(input, parsed.len()) => fx,
            _ => {
                return Err(invalid(
                    "csv",
                    format!(
                        "requires header {} (or with exchange_rate,functional_outstanding) and 1 to 500 rows directly, or up to 10000 rows from staged batches",
                        HEADER.join(",")
                    ),
                ));
            }
        };
        let expected_cols = if has_fx_cols {
            FX_HEADER.len()
        } else {
            HEADER.len()
        };
        let (_, setup) = store::settings(c, s.tenant(), company)
            .await?
            .ok_or(PayablesError::PayablesNotConfigured)?;
        let control = setup.payable_account_id;
        let chart = self.ledger.list_accounts_on(c, s, company).await?;
        if !chart.iter().any(|a| a.id == control && a.postable()) {
            return Err(invalid(
                "csv",
                "the payables control account must be active and postable",
            ));
        }
        let classified =
            Classified::check(Control::Payables, &classifications, &context, &chart, &book)?;
        classified.check_configured(Control::Payables, control, &context)?;
        let mut seen = BTreeSet::new();
        let mut docs = BTreeSet::new();
        let mut vendors = std::collections::BTreeMap::new();
        let codes: std::collections::HashSet<String> = parsed
            .iter()
            .skip(1)
            .filter_map(|row| row.get(1).map(|v| v.trim().to_owned()))
            .collect();
        let identities = PartyLinks::new(&self.parties)
            .by_codes(c, s, &codes)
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
        let mut vendor_ids = std::collections::HashMap::new();
        for row in c
            .query(
                "SELECT id, record_kind, record_id, active FROM finance_payables_vendors WHERE tenant_id=$1 AND company_id=$2 AND (record_kind, record_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))",
                &[&s.tenant(), &company, &kinds, &ids],
            )
            .await?
        {
            let (id, kind, record, active): (i64, String, String, bool) =
                (row.get(0), row.get(1), row.get(2), row.get(3));
            if let Some(&party) = by_party.get(&(kind.clone(), record)) {
                vendor_ids.insert((kind, party.code.clone()), (id, active, party));
            }
        }
        let mut recorded: Vec<(i64, String, String, i32)> = vec![];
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
            if row[1].is_empty()
                || row[1].chars().count() > 255
                || row[2].is_empty()
                || row[2].chars().count() > 200
            {
                return Err(fail(
                    "vendor_code and vendor_name are required, at most 255 and 200 characters",
                ));
            }
            if vendors
                .insert((row[9].to_owned(), row[1].to_owned()), row[2].to_owned())
                .is_some_and(|name| name != row[2])
            {
                return Err(fail("vendor_code identifies more than one name"));
            }
            if row[3].is_empty()
                || row[3].chars().count() > 100
                || !docs.insert((row[9].to_owned(), row[1].to_owned(), row[3].to_owned()))
            {
                return Err(fail(
                    "document_reference must contain 1 to 100 characters and be unique for the vendor",
                ));
            }
            if !["company", "person"].contains(&row[9]) {
                return Err(fail("party_kind must be company or person"));
            }
            let &(vendor_id, active, party) = vendor_ids.get(&(row[9].to_owned(),row[1].to_owned())).ok_or_else(|| {
                fail("vendor_code and party_kind must identify an existing Core-linked vendor of the current company")
            })?;
            Payables::billable(active, &party.status)
                .map_err(|e| vendor_refusal(e, &format!("row {}", index + 1)))?;
            if party.name.chars().count() > 200 {
                return Err(fail(
                    "the party's name exceeds the document's 200 character limit",
                ));
            }
            let vendor = json!({"id":vendor_id,"active":active,"party":{"kind":party.record_kind(),"id":party.record_id(),"code":party.code,"name":party.name,"status":party.status}});
            let party_key = vendors::key(vendor_id);
            recorded.push((
                vendor_id,
                party_key.clone(),
                row[3].to_owned(),
                index as i32 + 1,
            ));
            let date: Date = row[4]
                .parse()
                .map_err(|_| fail("document_date must be YYYY-MM-DD"))?;
            let is_credit = row[10] == "supplier_credit";
            if !["bill", "supplier_credit"].contains(&row[10]) {
                return Err(fail("item_kind must be bill or supplier_credit"));
            }
            let source_kind = row[11];
            if (!is_credit && source_kind != "bill")
                || (is_credit && !["credit_note", "payment"].contains(&source_kind))
            {
                return Err(fail("source_kind does not match the item kind"));
            }
            if row[12].is_empty() || row[12].chars().count() > 200 {
                return Err(fail("source_system must contain 1 to 200 characters"));
            }
            let row_ccy =
                currency::resolve_currency_on(c, s, &book, Some(row[13]), "currency_code")
                    .await
                    .map_err(|e| match e {
                        PayablesError::Invalid(es) => {
                            let msg = es
                                .into_iter()
                                .map(|f| format!("currency_code {}", f.message))
                                .collect::<Vec<_>>()
                                .join("; ");
                            fail(&msg)
                        }
                        other => other,
                    })?;
            let due = subledger::due_date(row[5], is_credit, date, context.entry.entry_date)
                .map_err(fail)?;
            let original = Money::parse(row[6], row_ccy.minor_units)
                .map_err(|_| fail("original_total must match the row currency precision"))?;
            let residual = Money::parse(row[7], row_ccy.minor_units)
                .map_err(|_| fail("outstanding must match the row currency precision"))?;
            if !original.is_positive() || !residual.is_positive() || residual > original {
                return Err(fail(
                    "outstanding must be positive and no greater than original_total",
                ));
            }
            let (exchange_rate, functional_outstanding) = if !has_fx_cols {
                if row_ccy.is_foreign {
                    return Err(fail(
                        "foreign-currency opening items require the exchange_rate and functional_outstanding columns",
                    ));
                }
                (Decimal::ONE, residual)
            } else {
                let raw_rate = row[15];
                let raw_func = row[16];
                let rate = if !row_ccy.is_foreign {
                    if raw_rate.is_empty() {
                        Decimal::ONE
                    } else {
                        let parsed_rate = currency::parse_rate_text(raw_rate, "exchange_rate")
                            .map_err(|_| fail("exchange_rate must be 1 for book currency"))?;
                        if parsed_rate != Decimal::ONE {
                            return Err(fail("exchange_rate must be 1 for book currency"));
                        }
                        Decimal::ONE
                    }
                } else {
                    if raw_rate.is_empty() {
                        return Err(fail(
                            "exchange_rate is required for foreign-currency opening items",
                        ));
                    }
                    currency::parse_rate_text(raw_rate, "exchange_rate")
                        .map_err(|_| fail("exchange_rate must be a positive decimal"))?
                };
                let expected_func = if row_ccy.is_foreign {
                    let converted = currency::convert_to_functional(
                        residual.amount(),
                        rate,
                        book.minor_units,
                        "functional_outstanding",
                    )
                    .map_err(|_| fail("functional_outstanding is out of range"))?;
                    if !converted.is_positive() {
                        return Err(fail(
                            "outstanding converts to zero in the book currency at this exchange rate",
                        ));
                    }
                    converted
                } else {
                    residual
                };
                let func = if raw_func.is_empty() {
                    expected_func
                } else {
                    let supplied = Money::parse(raw_func, book.minor_units).map_err(|_| {
                        fail("functional_outstanding must be a book-precision amount")
                    })?;
                    if !supplied.is_positive() {
                        return Err(fail("functional_outstanding must be positive"));
                    }
                    if supplied != expected_func {
                        return Err(fail(&format!(
                            "functional_outstanding must equal outstanding at the exchange rate ({})",
                            expected_func.display(book.minor_units)
                        )));
                    }
                    supplied
                };
                (rate, func)
            };
            let tax_facts =
                subledger::source_tax_facts(row[14], original, row_ccy.minor_units, true)
                    .map_err(|message| fail(&message))?;
            let account = chart
                .iter()
                .find(|a| a.code == row[8] && classified.controls.contains(&a.id))
                .ok_or_else(|| {
                    fail("control_account_code must identify an account classified as a payables control")
                })?;
            register
                .add(
                    account.id,
                    functional_outstanding,
                    is_credit,
                    book.minor_units,
                )
                .map_err(|e| fail(&e))?;
            rows.push(json!({"item_kind":row[10],"source_kind":source_kind,"source_system":row[12],"currency_code":row_ccy.code,"book_currency_code":book.currency_code,"exchange_rate":exchange_rate.normalize().to_string(),"functional_outstanding":functional_outstanding,"source_tax_facts":tax_facts,"source_id":row[0],"vendor_code":row[1],"party_kind":row[9],"vendor_name":row[2],"vendor_id":vendor_id,"vendor":vendor,"party_key":party_key,"document_reference":row[3],"document_date":date.to_string(),"due_date":if is_credit && row[5].is_empty() { Value::Null } else { json!(due.to_string()) },"original_total":original,"outstanding":residual,"settled_before_conversion":original-residual,"account_id":account.id,"account_code":account.code}));
        }
        if !recorded.is_empty() {
            let (ids, keys, numbers, rows_at): (Vec<i64>, Vec<String>, Vec<String>, Vec<i32>) =
                recorded.into_iter().fold(
                    (vec![], vec![], vec![], vec![]),
                    |mut acc, (a, b, c, d)| {
                        acc.0.push(a);
                        acc.1.push(b);
                        acc.2.push(c);
                        acc.3.push(d);
                        acc
                    },
                );
            if let Some(row) = c.query_opt("SELECT u.pos FROM unnest($3::bigint[],$4::text[],$5::text[],$6::int[]) AS u(vendor_id,party_key,doc,pos) JOIN finance_payables_documents d ON d.tenant_id=$1 AND d.company_id=$2 AND d.party_document_number=u.doc AND d.status<>'voided' AND d.party_key=u.party_key WHERE NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (i.batch_id=$7 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=i.batch_id))) ORDER BY u.pos LIMIT 1", &[&s.tenant(), &company, &ids, &keys, &numbers, &rows_at, &input["replaces_batch_id"].as_i64()]).await? {
                return Err(invalid("csv", format!("row {}: the vendor document is already recorded", row.get::<_, i32>(0))));
            }
        }
        let reconciliation = register.tie_out(
            Control::Payables,
            &classified.controls,
            &chart,
            &context,
            book.minor_units,
        )?;
        REGISTER
            .refuse_reused_rows(c, s, company, &rows, input)
            .await?;
        if replacement.is_none() && c.query_opt("SELECT id FROM finance_payables_documents WHERE tenant_id=$1 AND company_id=$2 AND status='posted' AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=finance_payables_documents.id) LIMIT 1",&[&s.tenant(),&company]).await?.is_some() {return Err(invalid("csv","import opening bills before posting ordinary bills"));}
        let balances = register.ledger_balances(Control::Payables);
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
            records: rows,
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
        mut rows: Self::Records,
    ) -> Result<Value> {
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
        let mut frozen = std::collections::HashMap::new();
        for facts in &mut rows {
            let vendor_id = facts["vendor_id"].as_i64().ok_or(Error::Invalid)?;
            if let std::collections::hash_map::Entry::Vacant(e) = frozen.entry(vendor_id) {
                e.insert(
                    self.frozen_vendor_party(
                        tx.sql(),
                        s,
                        facts["vendor"]["party"]["kind"]
                            .as_str()
                            .ok_or(Error::Invalid)?,
                        facts["vendor"]["party"]["id"]
                            .as_i64()
                            .ok_or(Error::Invalid)?,
                    )
                    .await
                    .map_err(|e| {
                        vendor_refusal(
                            e,
                            &format!("source {}", facts["source_id"].as_str().unwrap_or("")),
                        )
                    })?,
                );
            }
            facts["party"] = frozen[&vendor_id].clone();
        }
        let mut foreign_currencies = BTreeSet::new();
        for facts in &rows {
            if let Some(code) = facts["currency_code"].as_str() {
                if code != entry.currency_code {
                    foreign_currencies.insert(code.to_owned());
                }
            }
        }
        for code in foreign_currencies {
            currency::mark_used_on(
                &self.ledger,
                tx,
                s,
                &entry.currency_code,
                &code,
                "currency_code",
            )
            .await?;
        }
        tx.mutate(move |sql|Box::pin(async move {
            let (batch,change)=store::insert(sql,store::Table::OpeningBatch,json!({"tenant_id":tenant,"company_id":company,"source_reference":source,"source_csv":csv,"currency_code":entry.currency_code,"conversion_date":entry.entry_date.to_string(),"entry_id":entry.id,"entry_number":entry.entry_number,"recorded_by_user_id":actor,"recorded_by_impersonator_id":imp,"recorded_at":jiff::Timestamp::now().to_string()})).await?;
            let mut changes=vec![change];
            for facts in rows {
                let control = facts["account_id"].as_i64().ok_or(Error::Invalid)?;
                let (old,change)=store::insert(sql,store::Table::Documents,json!({"tenant_id":tenant,"company_id":company,"opening_batch_id":batch["id"],"document_type":if facts["item_kind"]=="supplier_credit" {"opening_credit"} else {"bill"},"status":"draft","party_key":facts["party_key"],"party_code":facts["party"]["party_code"],"party_name":facts["party"]["party_name"],"party_tax_id":facts["party"]["party_tax_identifier"],"party_registration_id":facts["party"]["party_registration_identifier"],"party_document_number":facts["document_reference"],"document_date":facts["document_date"],"due_date":if facts["due_date"].is_null() { &facts["document_date"] } else { &facts["due_date"] },"currency_code":facts["currency_code"],"book_currency_code":entry.currency_code,"exchange_rate":facts["exchange_rate"],"description":"Opening outstanding balance; no new purchase","total_net":facts["outstanding"],"total_tax":"0","total":facts["outstanding"],"functional_total_net":facts["functional_outstanding"],"functional_total_tax":"0","functional_total":facts["functional_outstanding"],"created_by_user_id":actor,"created_by_impersonator_id":imp})).await?;
                let id=old["id"].as_i64().ok_or(Error::Invalid)?;changes.push(change);
                changes.push(store::insert(sql,store::Table::Lines,json!({"tenant_id":tenant,"company_id":company,"document_id":id,"line_number":1,"description":"Opening outstanding balance; no new purchase","account_id":control,"amount":facts["outstanding"],"functional_amount":facts["functional_outstanding"],"tariff_code":""})).await?.1);
                let approved:Value=sql.query_one("UPDATE finance_payables_documents d SET status='approved',approved_by_user_id=$4,approved_by_impersonator_id=$5 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(d)",&[&tenant,&company,&id,&actor,&imp]).await?.get(0);
                changes.push(Change{kind:"finance.payables.document".into(),id,old,new:approved.clone()});
                let posted:Value=sql.query_one("UPDATE finance_payables_documents d SET status='posted',posted_by_user_id=$4,posted_by_impersonator_id=$5,payable_account_id=$6,entry_id=$7,entry_number=$8 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(d)",&[&tenant,&company,&id,&actor,&imp,&control,&entry.id,&entry.entry_number]).await?.get(0);
                changes.push(Change{kind:"finance.payables.document".into(),id,old:approved,new:posted});
                changes.push(store::insert(sql,store::Table::OpeningItem,json!({"tenant_id":tenant,"company_id":company,"batch_id":batch["id"],"source_id":facts["source_id"],"document_id":id,"currency_code":facts["currency_code"],"exchange_rate":facts["exchange_rate"],"functional_outstanding":facts["functional_outstanding"],"source_facts":facts})).await?.1);
            }
            Ok((batch,changes))
        })).await.map_err(Into::into)
    }
}

impl Payables {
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
            .write(
                c,
                s,
                company,
                POST_DOCUMENTS,
                "finance.payables.opening.stage",
            )
            .await?;
        let result = Conversion(self)
            .stage_opening_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub async fn import_opening_bills(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_DOCUMENTS,
                "finance.payables.opening.import",
            )
            .await?;
        let result = Conversion(self)
            .import_opening_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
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
        if c.query_opt("SELECT i.id FROM finance_payables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.batch_id=$3 AND (
 EXISTS(SELECT 1 FROM finance_payables_payment_allocations a JOIN finance_payables_payments p ON p.id=a.payment_id AND p.tenant_id=$1 AND p.company_id=$2 WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_payables_payments r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_payment_id=p.id))
 OR EXISTS(SELECT 1 FROM finance_payables_contra_settlements cs WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_payables_contra_reversals cr WHERE cr.tenant_id=$1 AND cr.company_id=$2 AND cr.contra_settlement_id=cs.id))
 OR EXISTS(SELECT 1 FROM finance_payables_prepayment_allocation_lines pal JOIN finance_payables_prepayment_allocations pa ON pa.id=pal.allocation_id AND pa.tenant_id=$1 AND pa.company_id=$2 WHERE pal.tenant_id=$1 AND pal.company_id=$2 AND pal.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_payables_prepayment_allocation_reversals par WHERE par.tenant_id=$1 AND par.company_id=$2 AND par.allocation_id=pa.id))
 OR EXISTS(SELECT 1 FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.corrects_document_id=i.document_id AND d.status<>'voided')
 OR EXISTS(SELECT 1 FROM finance_payables_payment_request_allocations l JOIN finance_payables_payment_requests r ON r.id=l.request_id AND r.tenant_id=$1 AND r.company_id=$2 WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.document_id=i.document_id AND NOT EXISTS(SELECT 1 FROM finance_payables_payment_request_events e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.request_id=r.id))) LIMIT 1",&[&s.tenant(),&company,&batch]).await?.is_some() {return Err(invalid("replaces_batch_id",subledger::DEPENDENTS));}
        Ok(())
    }
}

/// Refuse settlement before Bilibi owns processing, independently of the
/// original historical document date retained for aging.
pub(crate) async fn settlement_date(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: i64,
    date: jiff::civil::Date,
    field: &'static str,
) -> Result<()> {
    Ok(REGISTER
        .check_settlement_date(c, tenant, company, document, date, field)
        .await?)
}
