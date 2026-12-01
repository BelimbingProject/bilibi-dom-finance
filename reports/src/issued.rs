//! Issued report snapshots (Bilimbi `Bilimbi.Finance.Reports.Issued`): one
//! immutable row per issued report, with its content, chart, layout and
//! section membership as durable JSON. PostgreSQL stamps `issued_at` and
//! refuses update, delete and truncate. The evidence page exports the table
//! for the auditor's pack, as the pack's `issued-reports.csv`.
use crate::{
    authorize, refusal, Issue, Reports, ReportsError, Result, IMPLEMENTATION_VERSION, ISSUE, VIEW,
};
use bilibi_company::WriteError;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::{GenericClient, Row};

pub(crate) const DATASETS: &[&str] = &["issued", "conversion_signoff"];

const ISO: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";
const DEFAULT_LIMIT: i64 = 500;
const ISSUED_BODY_LIMIT: i64 = 1;
const FIELDS: &[&str] = &[
    "id",
    "tenant_id",
    "company_id",
    "kind",
    "implementation_version",
    "through_entry_number",
    "content",
    "chart",
    "layout",
    "membership",
    "issued_by_user_id",
    "issued_by_impersonator_id",
    "issued_at",
];

/// The stored copy of an issued report, as the database holds it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IssuedReport {
    pub id: i64,
    pub company_id: i64,
    pub kind: String,
    pub implementation_version: String,
    pub through_entry_number: i64,
    /// The report's figures, as its live read returned them.
    pub content: Value,
    /// The chart of accounts the figures were arranged by.
    pub chart: Value,
    /// `{"configured_sections": ...}`: the layout setting as it was read.
    pub layout: Value,
    /// For a statement, each covered account's section index
    /// (`account_sections`), the effective `sections` and `unmatched_codes`;
    /// `{}` for a trial balance.
    pub membership: Value,
    pub issued_by_user_id: i64,
    pub issued_by_impersonator_id: Option<i64>,
    /// ISO 8601 UTC, stamped by the database.
    pub issued_at: String,
}

pub(crate) struct NewIssued {
    pub tenant_id: i64,
    pub company_id: i64,
    pub kind: &'static str,
    pub implementation_version: &'static str,
    pub through_entry_number: i64,
    pub content: Value,
    pub chart: Value,
    pub layout: Value,
    pub membership: Value,
    pub issued_by_user_id: i64,
    pub issued_by_impersonator_id: Option<i64>,
}

fn columns() -> String {
    format!(
        "id,company_id,kind,implementation_version,through_entry_number,content,chart,layout,membership,\
         issued_by_user_id,issued_by_impersonator_id,to_char(issued_at,'{ISO}')"
    )
}

fn view(row: &Row) -> IssuedReport {
    IssuedReport {
        id: row.get(0),
        company_id: row.get(1),
        kind: row.get(2),
        implementation_version: row.get(3),
        through_entry_number: row.get(4),
        content: row.get(5),
        chart: row.get(6),
        layout: row.get(7),
        membership: row.get(8),
        issued_by_user_id: row.get(9),
        issued_by_impersonator_id: row.get(10),
        issued_at: row.get(11),
    }
}

pub(crate) async fn insert(
    client: &(impl GenericClient + Sync),
    new: &NewIssued,
) -> std::result::Result<IssuedReport, Error> {
    let row = client
        .query_one(
            &format!(
                "INSERT INTO finance_reports_issued(tenant_id,company_id,kind,implementation_version,\
                 through_entry_number,content,chart,layout,membership,issued_by_user_id,issued_by_impersonator_id,issued_at) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,now()) RETURNING {}",
                columns()
            ),
            &[
                &new.tenant_id,
                &new.company_id,
                &new.kind,
                &new.implementation_version,
                &new.through_entry_number,
                &new.content,
                &new.chart,
                &new.layout,
                &new.membership,
                &new.issued_by_user_id,
                &new.issued_by_impersonator_id,
            ],
        )
        .await?;
    Ok(view(&row))
}

/// What the audit records of an issue: the row without its JSON bodies, which
/// the immutable row itself keeps.
pub(crate) fn summary(issued: &IssuedReport) -> Value {
    json!({
        "company_id": issued.company_id,
        "kind": issued.kind,
        "implementation_version": issued.implementation_version,
        "through_entry_number": issued.through_entry_number,
        "issued_by_user_id": issued.issued_by_user_id,
        "issued_by_impersonator_id": issued.issued_by_impersonator_id,
        "issued_at": issued.issued_at,
    })
}

pub(crate) async fn find(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    id: i64,
) -> std::result::Result<Option<IssuedReport>, Error> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_reports_issued WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                columns()
            ),
            &[&tenant, &company_id, &id],
        )
        .await?
        .as_ref()
        .map(view))
}

pub(crate) async fn list_summaries(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    kind: Option<&str>,
    after: i64,
    excluded_kind: &str,
) -> std::result::Result<(Vec<Value>, Option<i64>), Error> {
    let rows = client
        .query(
            &format!(
                "SELECT id,kind,implementation_version,through_entry_number,issued_by_user_id,\
                 issued_by_impersonator_id,to_char(issued_at,'{ISO}') \
                 FROM finance_reports_issued \
                 WHERE tenant_id=$1 AND company_id=$2 AND kind <> $3 \
                 AND ($4::text IS NULL OR kind = $4) AND id > $5 ORDER BY id LIMIT 100"
            ),
            &[&tenant, &company_id, &excluded_kind, &kind, &after],
        )
        .await?;
    let records: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<_, i64>(0),
                "kind": row.get::<_, String>(1),
                "implementation_version": row.get::<_, String>(2),
                "through_entry_number": row.get::<_, i64>(3),
                "issued_by_user_id": row.get::<_, i64>(4),
                "issued_by_impersonator_id": row.get::<_, Option<i64>>(5),
                "issued_at": row.get::<_, String>(6),
            })
        })
        .collect();
    let next_after = (records.len() == 100)
        .then(|| records.last().and_then(|r| r["id"].as_i64()))
        .flatten();
    Ok((records, next_after))
}

/// One evidence page: the explicit fields, the rows and the cursor of the next
/// page (the last row's id when the page was full).
#[derive(Clone, Debug, Serialize)]
pub struct EvidencePage {
    pub fields: Vec<&'static str>,
    pub rows: Vec<Value>,
    pub next: Option<i64>,
}

pub(crate) fn page_options(
    dataset: &str,
    limit: Option<i64>,
    after: Option<i64>,
    excluded_kind: Option<&str>,
) -> Result<(i64, i64)> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let after = after.unwrap_or(0);
    if !DATASETS.contains(&dataset)
        || !(1..=500).contains(&limit)
        || after < 0
        || (dataset != "issued" && excluded_kind.is_some())
    {
        return Err(ReportsError::InvalidOption);
    }
    Ok((
        if dataset == "issued" {
            limit.min(ISSUED_BODY_LIMIT)
        } else {
            limit
        },
        after,
    ))
}

pub(crate) struct IssuedPage {
    ids: Vec<i64>,
    pub kinds: Vec<String>,
    next: Option<i64>,
}

pub(crate) async fn select_issued_page(
    client: &impl GenericClient,
    tenant: i64,
    company_id: i64,
    limit: Option<i64>,
    after: Option<i64>,
    excluded_kind: Option<&str>,
) -> Result<IssuedPage> {
    let (limit, after) = page_options("issued", limit, after, excluded_kind)?;
    let rows = client
        .query(
            "SELECT id,kind FROM finance_reports_issued \
             WHERE tenant_id=$1 AND company_id=$2 AND id>$3 \
               AND ($5::text IS NULL OR kind <> $5) ORDER BY id LIMIT $4",
            &[&tenant, &company_id, &after, &limit, &excluded_kind],
        )
        .await
        .map_err(Error::from)?;
    let ids = rows.iter().map(|row| row.get(0)).collect::<Vec<_>>();
    let kinds = rows.iter().map(|row| row.get(1)).collect::<Vec<_>>();
    let next = (rows.len() as i64 == limit)
        .then(|| ids.last().copied())
        .flatten();
    Ok(IssuedPage { ids, kinds, next })
}

pub(crate) async fn selected_issued_page(
    client: &impl GenericClient,
    tenant: i64,
    company_id: i64,
    selected: IssuedPage,
) -> Result<EvidencePage> {
    let row = client
        .query_one(
            &format!(
                "SELECT COALESCE(json_agg(t ORDER BY t.id),'[]'::json) FROM (SELECT id,tenant_id,company_id,kind,\
                 implementation_version,through_entry_number,content,chart,layout,membership,issued_by_user_id,\
                 issued_by_impersonator_id,to_char(issued_at,'{ISO}') AS issued_at FROM finance_reports_issued \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3)) t"
            ),
            &[&tenant, &company_id, &selected.ids],
        )
        .await
        .map_err(Error::from)?;
    let rows = match row.get::<_, Value>(0) {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    Ok(EvidencePage {
        fields: FIELDS.to_vec(),
        rows,
        next: selected.next,
    })
}

pub(crate) async fn page(
    client: &impl GenericClient,
    tenant: i64,
    company_id: i64,
    dataset: &str,
    limit: Option<i64>,
    after: Option<i64>,
    excluded_kind: Option<&str>,
) -> Result<EvidencePage> {
    let (limit, after) = page_options(dataset, limit, after, excluded_kind)?;
    if dataset == "conversion_signoff" {
        let fields = vec![
            "id",
            "tenant_id",
            "company_id",
            "report_id",
            "reviewer_reference",
            "note",
            "attestation",
            "signed_by_user_id",
            "signed_by_impersonator_id",
            "signed_at",
        ];
        let rows = client.query("SELECT id,tenant_id,company_id,report_id,reviewer_reference,note,attestation,signed_by_user_id,signed_by_impersonator_id,to_char(signed_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM finance_reports_conversion_signoffs WHERE tenant_id=$1 AND company_id=$2 AND id>$3 ORDER BY id LIMIT $4", &[&tenant,&company_id,&after,&limit]).await.map_err(Error::from)?.iter().map(|r| json!({"id":r.get::<_,i64>(0),"tenant_id":r.get::<_,i64>(1),"company_id":r.get::<_,i64>(2),"report_id":r.get::<_,i64>(3),"reviewer_reference":r.get::<_,String>(4),"note":r.get::<_,String>(5),"attestation":r.get::<_,String>(6),"signed_by_user_id":r.get::<_,i64>(7),"signed_by_impersonator_id":r.get::<_,Option<i64>>(8),"signed_at":r.get::<_,String>(9)})).collect::<Vec<_>>();
        let next = (rows.len() as i64 == limit)
            .then(|| rows.last().and_then(|r| r["id"].as_i64()))
            .flatten();
        return Ok(EvidencePage { fields, rows, next });
    }
    let selected = select_issued_page(
        client,
        tenant,
        company_id,
        Some(limit),
        Some(after),
        excluded_kind,
    )
    .await?;
    selected_issued_page(client, tenant, company_id, selected).await
}

pub(crate) struct IssuedPayload {
    pub kind: &'static str,
    pub through_entry_number: i64,
    pub content: Value,
    pub chart: Value,
    pub layout: Value,
    pub membership: Value,
    pub fingerprint: String,
}

pub(crate) enum LiveStatement {
    Profit(crate::ProfitAndLoss),
    Balance(crate::BalanceSheet),
    Cash(crate::CashPosition),
    CashFlow(Box<crate::CashFlow>),
    Equity(crate::ChangesInEquity),
}

fn assemble_issued_payload(
    kind: &'static str,
    through: i64,
    content: Value,
    accounts: &[bilibi_finance_ledger::Account],
    layout: Value,
    classifications: Value,
    membership: Value,
) -> Result<IssuedPayload> {
    let chart_json = crate::json(&accounts)?;
    let layout_json = json!({
        "configured_sections": layout,
        "cash_flow_classifications": classifications,
    });
    let fingerprint = snapshot_fingerprint(
        kind,
        through,
        &content,
        &chart_json,
        &layout_json,
        &membership,
    );
    Ok(IssuedPayload {
        kind,
        through_entry_number: through,
        content,
        chart: chart_json,
        layout: layout_json,
        membership,
        fingerprint,
    })
}

fn snapshot_fingerprint(
    kind: &str,
    through: i64,
    content: &Value,
    chart: &Value,
    layout: &Value,
    membership: &Value,
) -> String {
    let encoded = json!({
        "kind": kind,
        "through_entry_number": through,
        "content": content,
        "chart": chart,
        "layout": layout,
        "membership": membership,
    })
    .to_string();
    Sha256::digest(encoded.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Reports {
    pub(crate) async fn load_live_statement(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        issue: &Issue,
        through_entry_number: Option<i64>,
        include_fingerprint: bool,
    ) -> Result<(LiveStatement, Option<String>)> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let sql = &**client;
        match issue {
            Issue::ProfitAndLoss(periods) => {
                let (report, read, arranged) = self
                    .profit_and_loss_read(sql, scope, company_id, periods, through_entry_number)
                    .await?;
                let fp = if include_fingerprint {
                    let cls = self.classifications_setting(sql, scope, company_id).await?;
                    Some(
                        assemble_issued_payload(
                            issue.kind(),
                            read.through_entry_number,
                            crate::json(&report)?,
                            &read.accounts,
                            read.layout,
                            cls,
                            arranged.to_json(),
                        )?
                        .fingerprint,
                    )
                } else {
                    None
                };
                Ok((LiveStatement::Profit(report), fp))
            }
            Issue::BalanceSheet(dates) => {
                let (report, read, arranged) = self
                    .balance_sheet_read(sql, scope, company_id, dates, through_entry_number)
                    .await?;
                let fp = if include_fingerprint {
                    let cls = self.classifications_setting(sql, scope, company_id).await?;
                    Some(
                        assemble_issued_payload(
                            issue.kind(),
                            read.through_entry_number,
                            crate::json(&report)?,
                            &read.accounts,
                            read.layout,
                            cls,
                            arranged.to_json(),
                        )?
                        .fingerprint,
                    )
                } else {
                    None
                };
                Ok((LiveStatement::Balance(report), fp))
            }
            Issue::CashPosition(dates) => {
                let (report, read, arranged) = self
                    .cash_position_read(sql, scope, company_id, dates, through_entry_number)
                    .await?;
                let fp = if include_fingerprint {
                    let cls = self.classifications_setting(sql, scope, company_id).await?;
                    Some(
                        assemble_issued_payload(
                            issue.kind(),
                            read.through_entry_number,
                            crate::json(&report)?,
                            &read.accounts,
                            read.layout,
                            cls,
                            arranged.to_json(),
                        )?
                        .fingerprint,
                    )
                } else {
                    None
                };
                Ok((LiveStatement::Cash(report), fp))
            }
            Issue::CashFlow(periods) => {
                let (report, read, cls, membership) = self
                    .cash_flow_read(sql, scope, company_id, periods, through_entry_number)
                    .await?;
                let fp = if include_fingerprint {
                    Some(
                        assemble_issued_payload(
                            issue.kind(),
                            read.through_entry_number,
                            crate::json(&report)?,
                            &read.accounts,
                            read.layout,
                            cls,
                            membership,
                        )?
                        .fingerprint,
                    )
                } else {
                    None
                };
                Ok((LiveStatement::CashFlow(Box::new(report)), fp))
            }
            Issue::ChangesInEquity(periods) => {
                let (report, read, membership) = self
                    .changes_in_equity_read(sql, scope, company_id, periods, through_entry_number)
                    .await?;
                let fp = if include_fingerprint {
                    let cls = self.classifications_setting(sql, scope, company_id).await?;
                    Some(
                        assemble_issued_payload(
                            issue.kind(),
                            read.through_entry_number,
                            crate::json(&report)?,
                            &read.accounts,
                            read.layout,
                            cls,
                            membership,
                        )?
                        .fingerprint,
                    )
                } else {
                    None
                };
                Ok((LiveStatement::Equity(report), fp))
            }
            Issue::TrialBalance(_) => Err(ReportsError::InvalidOption),
        }
    }

    pub(crate) async fn build_issued_payload(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        issue: &Issue,
        through_entry_number: Option<i64>,
    ) -> Result<IssuedPayload> {
        authorize(sql, scope, company_id, ISSUE).await?;
        let (content, chart, layout, classifications, membership, through) = match issue {
            Issue::ProfitAndLoss(periods) => {
                let (report, read, arranged) = self
                    .profit_and_loss_read(sql, scope, company_id, periods, through_entry_number)
                    .await?;
                let cls = self.classifications_setting(sql, scope, company_id).await?;
                (
                    crate::json(&report)?,
                    read.accounts,
                    read.layout,
                    cls,
                    arranged.to_json(),
                    read.through_entry_number,
                )
            }
            Issue::BalanceSheet(dates) => {
                let (report, read, arranged) = self
                    .balance_sheet_read(sql, scope, company_id, dates, through_entry_number)
                    .await?;
                let cls = self.classifications_setting(sql, scope, company_id).await?;
                (
                    crate::json(&report)?,
                    read.accounts,
                    read.layout,
                    cls,
                    arranged.to_json(),
                    read.through_entry_number,
                )
            }
            Issue::CashPosition(dates) => {
                let (report, read, arranged) = self
                    .cash_position_read(sql, scope, company_id, dates, through_entry_number)
                    .await?;
                let cls = self.classifications_setting(sql, scope, company_id).await?;
                (
                    crate::json(&report)?,
                    read.accounts,
                    read.layout,
                    cls,
                    arranged.to_json(),
                    read.through_entry_number,
                )
            }
            Issue::CashFlow(periods) => {
                let (report, read, cls, membership) = self
                    .cash_flow_read(sql, scope, company_id, periods, through_entry_number)
                    .await?;
                (
                    crate::json(&report)?,
                    read.accounts,
                    read.layout,
                    cls,
                    membership,
                    read.through_entry_number,
                )
            }
            Issue::ChangesInEquity(periods) => {
                let (report, read, membership) = self
                    .changes_in_equity_read(sql, scope, company_id, periods, through_entry_number)
                    .await?;
                let cls = self.classifications_setting(sql, scope, company_id).await?;
                (
                    crate::json(&report)?,
                    read.accounts,
                    read.layout,
                    cls,
                    membership,
                    read.through_entry_number,
                )
            }
            Issue::TrialBalance(as_of) => {
                let report = self
                    .ledger
                    .trial_balance_on(sql, scope, company_id, *as_of, through_entry_number)
                    .await?;
                let chart = self.ledger.list_accounts_on(sql, scope, company_id).await?;
                let layout = self.layout(sql, scope, company_id).await?;
                let cls = self.classifications_setting(sql, scope, company_id).await?;
                let through = report.through_entry_number;
                (
                    crate::json(&report)?,
                    chart,
                    layout,
                    cls,
                    json!({}),
                    through,
                )
            }
        };
        assemble_issued_payload(
            issue.kind(),
            through,
            content,
            &chart,
            layout,
            classifications,
            membership,
        )
    }

    pub(crate) async fn insert_issued_payload_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        payload: IssuedPayload,
    ) -> Result<IssuedReport> {
        let new = NewIssued {
            tenant_id: scope.tenant(),
            company_id,
            kind: payload.kind,
            implementation_version: IMPLEMENTATION_VERSION,
            through_entry_number: payload.through_entry_number,
            content: payload.content,
            chart: payload.chart,
            layout: payload.layout,
            membership: payload.membership,
            issued_by_user_id: scope.user(),
            issued_by_impersonator_id: scope.impersonator().map(|operator| operator.user()),
        };
        tx.mutate(move |sql| {
            Box::pin(async move {
                let stored = insert(sql, &new).await?;
                let change = Change {
                    kind: "finance.reports.issued".into(),
                    id: stored.id,
                    old: Value::Null,
                    new: summary(&stored),
                };
                Ok((stored, vec![change]))
            })
        })
        .await
        .map_err(ReportsError::from)
    }

    pub(crate) async fn issue_report_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        issue: &Issue,
        through_entry_number: Option<i64>,
    ) -> Result<IssuedReport> {
        authorize(tx.sql(), scope, company_id, ISSUE).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true)
            .await
            .map_err(|error| match error {
                WriteError::NotFound => ReportsError::CompanyNotFound,
                WriteError::Archived => ReportsError::CompanyArchived,
                WriteError::Access(error) => refusal(error),
                WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => {
                    ReportsError::Failed(Error::Internal)
                }
            })?;
        let payload = self
            .build_issued_payload(tx.sql(), scope, company_id, issue, through_entry_number)
            .await?;
        self.insert_issued_payload_on(tx, scope, company_id, payload)
            .await
    }
}
