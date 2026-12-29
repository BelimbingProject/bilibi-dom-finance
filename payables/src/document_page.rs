//! The Bills list's reads: one bounded page with where each bill's money is,
//! and the three figures above the list. Both read "overdue" against one day,
//! `as_of`, which a page sends as today where the company is.
use crate::*;
use bilibi_database::Db;
use bilibi_finance_ledger::{Owed, OwedSummary, Tally};

/// An opening bill a later opening register replaced: it stays as source
/// evidence and owes nothing.
const REPLACED: &str = "EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id)";
/// What a posted bill still owes after every debit note, payment and
/// settlement on record (`store::outstanding` for one bill).
const OWED: &str = "finance_payables_residual($1,$2,d.id,'9999-12-31'::date,9223372036854775807,9223372036854775807)";
const FUNC_OWED: &str = "finance_payables_functional_residual($1,$2,d.id,'9999-12-31'::date,9223372036854775807,9223372036854775807)";
/// A bill's three-way match as the list names it, or NULL without order lines.
const MATCH: &str = "CASE WHEN d.document_type<>'bill' OR d.status='voided' OR NOT EXISTS(SELECT 1 FROM finance_payables_document_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.document_id=d.id AND l.order_line_id IS NOT NULL) THEN NULL WHEN EXISTS(SELECT 1 FROM finance_payables_match_reviews r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.document_id=d.id AND r.status='open') THEN 'review_needed' ELSE COALESCE((SELECT CASE e.event WHEN 'posted' THEN CASE WHEN EXISTS(SELECT 1 FROM finance_payables_match_lines ml JOIN finance_payables_match_exceptions me ON me.match_line_id=ml.id AND me.tenant_id=$1 AND me.company_id=$2 WHERE ml.tenant_id=$1 AND ml.company_id=$2 AND ml.event_id=e.id) THEN 'posted_with_exceptions' ELSE 'matched' END WHEN 'held' THEN 'held' ELSE 'exception_approved' END FROM finance_payables_match_events e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.document_id=d.id ORDER BY e.id DESC LIMIT 1),'pending') END";

/// The statuses that say where a posted bill's money is.
const MONEY: [&str; 3] = ["unpaid", "overdue", "paid"];

fn order_by(sort_by: DocumentSort, sort_dir: SortDirection) -> &'static str {
    match (sort_by, sort_dir) {
        (DocumentSort::DocumentDate, SortDirection::Asc) => "d.document_date ASC, d.id ASC",
        (DocumentSort::DocumentDate, SortDirection::Desc) => "d.document_date DESC, d.id DESC",
        (DocumentSort::DocumentNumber, SortDirection::Asc) => {
            "d.document_number ASC NULLS LAST, d.id ASC"
        }
        (DocumentSort::DocumentNumber, SortDirection::Desc) => {
            "d.document_number DESC NULLS LAST, d.id DESC"
        }
        (DocumentSort::PartyDocumentNumber, SortDirection::Asc) => {
            "d.party_document_number ASC NULLS LAST, d.id ASC"
        }
        (DocumentSort::PartyDocumentNumber, SortDirection::Desc) => {
            "d.party_document_number DESC NULLS LAST, d.id DESC"
        }
        (DocumentSort::DueDate, SortDirection::Asc) => "d.due_date ASC, d.id ASC",
        (DocumentSort::DueDate, SortDirection::Desc) => "d.due_date DESC, d.id DESC",
        (DocumentSort::PartyName, SortDirection::Asc) => "lower(d.party_name) ASC, d.id ASC",
        (DocumentSort::PartyName, SortDirection::Desc) => "lower(d.party_name) DESC, d.id DESC",
        (DocumentSort::Total, SortDirection::Asc) => "d.functional_total ASC, d.id ASC",
        (DocumentSort::Total, SortDirection::Desc) => "d.functional_total DESC, d.id DESC",
        (DocumentSort::Status, SortDirection::Asc) => "d.status ASC, d.id ASC",
        (DocumentSort::Status, SortDirection::Desc) => "d.status DESC, d.id DESC",
    }
}

pub(crate) fn query_from_json(v: &serde_json::Value) -> Result<DocumentPageQuery> {
    let opt = |field: &str| v[field].as_str().map(str::to_owned);
    let as_of = match v.get("as_of").filter(|d| !d.is_null()) {
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| invalid("as_of", "is required"))?
                .parse()
                .map_err(|_| invalid("as_of", "has invalid format"))?,
        ),
        None => None,
    };
    let sort_by = match v.get("sort_by").filter(|s| !s.is_null()) {
        Some(value) => value
            .as_str()
            .and_then(DocumentSort::parse)
            .ok_or(PayablesError::InvalidOption)?,
        None => DocumentSort::DocumentDate,
    };
    let sort_dir = match v.get("sort_dir").filter(|s| !s.is_null()) {
        Some(value) => value
            .as_str()
            .and_then(SortDirection::parse)
            .ok_or(PayablesError::InvalidOption)?,
        None => SortDirection::Desc,
    };
    Ok(DocumentPageQuery {
        source: opt("source"),
        document_type: opt("document_type"),
        status: opt("status"),
        search: opt("search").unwrap_or_default(),
        page: v["page"].as_i64().unwrap_or(1),
        page_size: v["page_size"].as_i64().unwrap_or(25),
        as_of,
        sort_by,
        sort_dir,
    })
}

pub(crate) fn page_schema_props() -> serde_json::Value {
    serde_json::json!({
        "source":{"type":"string","enum":["ordinary","opening"]},
        "status":{"type":"string","enum":["draft","approved","held","posted","unpaid","overdue","paid","voided","not_posted"],"description":"unpaid: posted bills still owed, overdue ones included. overdue: unpaid and due before as_of. paid: posted bills with nothing owed. not_posted: draft, approved or held bills."},
        "as_of":{"type":"string","format":"date","description":"The day overdue is counted against: today where the company is. Defaults to that day."},
        "document_type":{"type":"string","enum":["bill","debit_note","opening_credit"]},
        "search":{"type":"string","maxLength":255},
        "page":{"type":"integer","minimum":1},
        "page_size":{"type":"integer","enum":[25,50,100]},
        "sort_by":{"type":"string","enum":["document_date","document_number","party_document_number","due_date","party_name","total","status"]},
        "sort_dir":{"type":"string","enum":["asc","desc"]}
    })
}

impl Payables {
    pub async fn page_documents(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &DocumentPageQuery,
    ) -> Result<DocumentPage> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        self.page_documents_on(&**c, s, company, q).await
    }

    pub(crate) async fn page_documents_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        q: &DocumentPageQuery,
    ) -> Result<DocumentPage> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        if q.document_type
            .as_deref()
            .is_some_and(|k| !matches!(k, "bill" | "debit_note" | "opening_credit"))
            || q.status.as_deref().is_some_and(|k| {
                !matches!(
                    k,
                    "draft" | "approved" | "held" | "posted" | "voided" | "not_posted"
                ) && !MONEY.contains(&k)
            })
            || q.source
                .as_deref()
                .is_some_and(|source| !matches!(source, "ordinary" | "opening"))
            || q.page < 1
            || ![25, 50, 100].contains(&q.page_size)
            || q.search.chars().count() > 255
        {
            return Err(PayablesError::InvalidOption);
        }
        let search = q.search.trim();
        let as_of = match q.as_of {
            Some(day) => day,
            None => {
                let company =
                    bilibi_party_ids::OrganisationId::new(company).map_err(|_| Error::Invalid)?;
                bilibi_datetime::company_today(c, s, Some(company)).await?
            }
        };
        let day = as_of.to_string();
        // Bilimbi page_documents: literal substring search in the party's
        // snapshot and own number, then clamp before reading the last page.
        let filter = format!(" FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND ($3::text IS NULL OR d.document_type=$3) AND ($4::text IS NULL OR ($4='not_posted' AND d.document_type='bill' AND d.status IN ('draft','approved','held')) OR ($4 IN ('unpaid','overdue','paid') AND d.document_type='bill' AND d.status='posted' AND NOT {REPLACED} AND CASE $4 WHEN 'paid' THEN {OWED}<=0 WHEN 'overdue' THEN {OWED}>0 AND d.due_date<$7::text::date ELSE {OWED}>0 END) OR ($4 NOT IN ('unpaid','overdue','paid','not_posted') AND d.status=$4)) AND (strpos(lower(d.party_code),lower($5))>0 OR strpos(lower(d.party_name),lower($5))>0 OR strpos(lower(COALESCE(d.party_document_number,'')),lower($5))>0) AND ($6::text IS NULL OR EXISTS (SELECT 1 FROM finance_payables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id)=($6='opening'))");
        let total: i64 = c
            .query_opt(
                &format!("SELECT count(*){filter}"),
                &[
                    &s.tenant(),
                    &company,
                    &q.document_type,
                    &q.status,
                    &search,
                    &q.source,
                    &day,
                ],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let page = q.page.min(((total + q.page_size - 1) / q.page_size).max(1));
        let offset = (page - 1) * q.page_size;
        let order = order_by(q.sort_by, q.sort_dir);
        let rows = c
            .query(
                &format!("SELECT d.id,d.document_number,d.document_type,d.party_code,d.party_name,d.party_document_number,d.document_date::text,d.total,d.currency_code,d.status,{MATCH},EXISTS(SELECT 1 FROM finance_payables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id),d.due_date::text,{REPLACED},CASE WHEN d.document_type IN ('bill','opening_credit') AND d.status='posted' THEN CASE WHEN {REPLACED} THEN 0 ELSE {OWED} END END,d.book_currency_code,d.exchange_rate,d.functional_total,CASE WHEN d.document_type IN ('bill','opening_credit') AND d.status='posted' THEN CASE WHEN {REPLACED} THEN 0 ELSE {FUNC_OWED} END END{filter} ORDER BY {order} LIMIT $8 OFFSET $9"),
                &[&s.tenant(), &company, &q.document_type, &q.status, &search, &q.source, &day, &q.page_size, &offset],
            )
            .await?;
        let documents = rows
            .into_iter()
            .map(|row| {
                let document_type: String = row.get(2);
                let status: String = row.get(9);
                let total: Decimal = row.get(7);
                let due_date: String = row.get(12);
                let replaced: bool = row.get(13);
                let outstanding: Option<Decimal> = row.get(14);
                let owed = outstanding
                    .filter(|_| document_type == "bill" && status == "posted" && !replaced)
                    .map(|owed| Owed::of(total, owed, due_date.parse().ok(), as_of));
                DocumentPageRow {
                    id: row.get(0),
                    document_number: row.get(1),
                    document_type,
                    party_code: row.get(3),
                    party_name: row.get(4),
                    party_document_number: row.get(5),
                    document_date: row.get(6),
                    due_date,
                    total,
                    outstanding,
                    currency_code: row.get(8),
                    book_currency_code: row.get(15),
                    exchange_rate: row.get::<_, Decimal>(16).normalize(),
                    functional_total: row.get(17),
                    functional_outstanding: row.get(18),
                    status,
                    match_status: row.get(10),
                    opening: row.get(11),
                    replaced,
                    payment_status: owed.map(|o| o.payment_status),
                    days_overdue: owed.and_then(|o| o.days_overdue),
                }
            })
            .collect();
        Ok(DocumentPage {
            documents,
            total,
            page,
            page_size: q.page_size,
            as_of: day,
        })
    }

    /// Bills not posted yet (draft, approved or held), posted bills still
    /// owed, and those of them past their due date, read against `as_of`
    /// (today in UTC when absent).
    pub async fn summarize_documents(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        as_of: Option<Date>,
    ) -> Result<OwedSummary> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        self.summarize_documents_on(&**c, s, company, as_of).await
    }

    pub(crate) async fn summarize_documents_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        as_of: Option<Date>,
    ) -> Result<OwedSummary> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        let day = match as_of {
            Some(day) => day.to_string(),
            None => c
                .query_opt(
                    "SELECT base_company_today($1,$2)::text",
                    &[&s.tenant(), &company],
                )
                .await?
                .ok_or(Error::Internal)?
                .get(0),
        };
        let row = c
            .query_opt(
                &format!("SELECT count(*) FILTER (WHERE t.status<>'posted'),COALESCE(sum(t.functional_total) FILTER (WHERE t.status<>'posted'),0),count(*) FILTER (WHERE t.owed>0),COALESCE(sum(t.func_owed) FILTER (WHERE t.owed>0),0),count(*) FILTER (WHERE t.owed>0 AND t.due_date<$3::text::date),COALESCE(sum(t.func_owed) FILTER (WHERE t.owed>0 AND t.due_date<$3::text::date),0),max($3::text::date-t.due_date) FILTER (WHERE t.owed>0 AND t.due_date<$3::text::date) FROM (SELECT d.status,d.functional_total,d.due_date,CASE WHEN d.status='posted' AND NOT {REPLACED} THEN {OWED} ELSE 0 END AS owed,CASE WHEN d.status='posted' AND NOT {REPLACED} THEN {FUNC_OWED} ELSE 0 END AS func_owed FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.document_type='bill' AND d.status IN ('draft','approved','held','posted')) t"),
                &[&s.tenant(), &company, &day],
            )
            .await?
            .ok_or(Error::Internal)?;
        let oldest: Option<i32> = row.get(6);
        Ok(OwedSummary {
            as_of: day,
            not_posted: Tally {
                count: row.get(0),
                amount: row.get(1),
            },
            awaiting_payment: Tally {
                count: row.get(2),
                amount: row.get(3),
            },
            overdue: Tally {
                count: row.get(4),
                amount: row.get(5),
            },
            oldest_days_overdue: oldest.map(i64::from),
        })
    }

    // A record drill-down replays the report tuple; its current remaining
    // amount must never replace the historical figure a person followed.
    pub(super) async fn document_at_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        s: &Scope,
        company: i64,
        document: i64,
        input: &serde_json::Value,
    ) -> Result<(Document, serde_json::Value)> {
        let day: Date = input["as_of"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| invalid("as_of", "must be YYYY-MM-DD"))?;
        bilibi_company::authorize_work_target(client, s, company, VIEW)
            .await
            .map_err(crate::refusal)?;
        let book = self.ledger.get_book_on(client, s, company).await?;
        let (entry, batch, settlement) = crate::settlements::report_pins(
            client,
            s,
            company,
            (
                input["through_entry_number"].as_i64(),
                input["through_opening_batch_id"].as_i64(),
                input["through_settlement_number"].as_i64(),
            ),
            day,
        )
        .await?;
        let day_text = day.to_string();
        let residual_row = client.query_opt("SELECT CASE WHEN d.document_date<=$3::text::date AND d.entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date) OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id AND x.batch_id<=$5 AND x.effective_date<=$3::text::date))) THEN finance_payables_residual($1,$2,d.id,$3::text::date,$4,$6) ELSE 0 END, CASE WHEN d.document_date<=$3::text::date AND d.entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date) OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id AND x.batch_id<=$5 AND x.effective_date<=$3::text::date))) THEN finance_payables_functional_residual($1,$2,d.id,$3::text::date,$4,$6) ELSE 0 END FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$7 AND d.document_type IN ('bill','opening_credit') AND d.status='posted' AND d.document_date<=$3::text::date AND d.entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date)))",&[&s.tenant(),&company,&day_text,&entry,&batch,&settlement,&document]).await.map_err(Error::from)?.ok_or(PayablesError::DocumentNotFound)?;
        let amount: rust_decimal::Decimal = residual_row.get(0);
        let functional_amount: rust_decimal::Decimal = residual_row.get(1);
        let mut record = crate::store::document(client, s.tenant(), company, document)
            .await?
            .ok_or(PayablesError::DocumentNotFound)?;
        let doc_units =
            crate::currency::minor_units_for_client(client, &book, &record.currency_code).await?;
        let amount =
            Money::new(amount, doc_units).map_err(|e| invalid("document_id", e.to_string()))?;
        let functional_amount = Money::new(functional_amount, book.minor_units)
            .map_err(|e| invalid("document_id", e.to_string()))?;
        let events: Vec<serde_json::Value> = client.query("SELECT to_jsonb(e)-'review' FROM finance_payables_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND (e.credit_document_id=$3 OR e.target_document_id=$3) AND e.effective_date<=$4::text::date AND e.settlement_number<=$5 AND (e.entry_number IS NULL OR e.entry_number<=$6) ORDER BY e.settlement_number",&[&s.tenant(),&company,&document,&day_text,&settlement,&entry]).await.map_err(Error::from)?.iter().map(|r|r.get(0)).collect();
        if let Some(opening) = &mut record.opening {
            let opening_batch = opening["batch_id"].as_i64();
            opening["replaced_by_batch_id"] = match opening_batch {
                Some(opening_batch) => client
                    .query_opt("SELECT batch_id FROM finance_payables_opening_decisions WHERE tenant_id=$1 AND company_id=$2 AND replaces_batch_id=$3 AND batch_id<=$4 AND effective_date<=$5::text::date", &[&s.tenant(), &company, &opening_batch, &batch, &day_text])
                    .await
                    .map_err(Error::from)?
                    .map_or(serde_json::Value::Null, |row| serde_json::json!(row.get::<_, i64>(0))),
                None => serde_json::Value::Null,
            };
        }
        record.match_events.clear();
        record.match_reviews.clear();
        record.match_status = None;
        record.settlements = events;
        record.contra_settlements = crate::store::contra_settlements_at(
            client,
            s.tenant(),
            company,
            document,
            Some((&day_text, entry)),
        )
        .await?;
        record.outstanding = Some(amount);
        record.functional_outstanding = Some(functional_amount);
        Ok((
            record,
            serde_json::json!({"as_of":day_text,"through_entry_number":entry,"through_opening_batch_id":batch,"through_settlement_number":settlement}),
        ))
    }
}
