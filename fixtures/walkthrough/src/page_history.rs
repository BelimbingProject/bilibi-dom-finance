//! The History the host mounts on each Finance page, read as a person reads
//! it: the page's address goes in, the panel or a refusal comes out.
//!
//! [`every_page`] walks every page that shows changes over whatever records a
//! database holds, so the audited values each page asks for are checked
//! against what the facades really wrote.
use bilibi_database::{Db, Error};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// A signed-in person working in one company.
pub async fn reader(
    db: &Db,
    services: &Services,
    tenant: i64,
    user: i64,
    company: Option<i64>,
) -> Outcome<Scope> {
    crate::sign_in(db, services, tenant, user).await?;
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    let client = db.get().await?;
    Ok(authentication
        .authenticate_session(&**client, tenant, user, None, company, String::new())
        .await?)
}

/// The panel the host draws on a page for `reader`, or its refusal. The
/// address is what the browser sends: the route parameters and the query
/// values the page's declaration names.
pub async fn panel(
    db: &mut Db,
    services: &Services,
    reader: &Scope,
    service: &str,
    operation: &str,
    address: &Value,
) -> Outcome<Result<String, Error>> {
    let history = services.get::<PageService<Scope, Error>>("base/audit_views.history")?;
    let path = HashMap::from([
        ("panel".to_owned(), "page-history".to_owned()),
        ("service".to_owned(), service.to_owned()),
        ("operation".to_owned(), operation.to_owned()),
        ("address".to_owned(), address.to_string()),
    ]);
    let mounted = history
        .0
        .mount(PageRequest {
            db,
            operation: "page",
            scope: Some(reader),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await;
    let mut panel = match mounted {
        Ok(panel) => panel.ok_or("the History panel did not mount")?,
        Err(error) => return Ok(Err(error)),
    };
    Ok(panel
        .update(LiveRequest {
            db,
            scope: reader,
            credential: &crate::session_token(reader),
            input: LiveInput::Refresh,
        })
        .await
        .map(|body| body.html))
}

/// How many changes a panel says it lists: "History (3)", or "History (50+)".
pub fn changes(html: &str) -> usize {
    html.split_once("History (")
        .map(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

/// A page that shows changes, and the companies and records to open it for:
/// `(company_id, id)` rows. `query` pages also send `company`.
pub struct Page {
    pub service: &'static str,
    pub operation: &'static str,
    records: &'static str,
    company_in_address: bool,
}

const fn page(service: &'static str, operation: &'static str, records: &'static str) -> Page {
    Page {
        service,
        operation,
        records,
        company_in_address: false,
    }
}

const BOOKS: &str = "SELECT company_id,company_id FROM finance_ledger_books WHERE tenant_id=1";

/// Every page declared with changes to show, in the order of the modules.
pub const PAGES: &[Page] = &[
    page("finance/ledger.pages", "book", BOOKS),
    Page {
        company_in_address: true,
        ..page(
            "finance/ledger.pages",
            "account",
            "SELECT company_id,id FROM finance_ledger_accounts WHERE tenant_id=1 AND NOT is_group",
        )
    },
    Page {
        company_in_address: true,
        ..page(
            "finance/ledger.pages",
            "group",
            "SELECT company_id,id FROM finance_ledger_accounts WHERE tenant_id=1 AND is_group",
        )
    },
    page(
        "finance/ledger.pages",
        "journal",
        "SELECT company_id,id FROM finance_ledger_journals WHERE tenant_id=1",
    ),
    page(
        "finance/ledger.pages",
        "dimension",
        "SELECT company_id,id FROM finance_ledger_dimensions WHERE tenant_id=1",
    ),
    page("finance/ledger.pages", "inventory", BOOKS),
    page(
        "finance/ledger.pages",
        "contra",
        "SELECT company_id,id FROM finance_ledger_contras WHERE tenant_id=1",
    ),
    page("finance/ledger.pages", "exchange_rates", BOOKS),
    Page {
        company_in_address: true,
        ..page("finance/ledger.pages", "years", BOOKS)
    },
    page("finance/payables.pages", "vendors", BOOKS),
    page(
        "finance/payables.pages",
        "bill",
        "SELECT company_id,id FROM finance_payables_documents WHERE tenant_id=1",
    ),
    page(
        "finance/payables.pages",
        "payment",
        "SELECT company_id,id FROM finance_payables_payment_requests WHERE tenant_id=1",
    ),
    page(
        "finance/payables.pages",
        "payment_batch",
        "SELECT company_id,id FROM finance_payables_payment_batches WHERE tenant_id=1",
    ),
    page(
        "finance/payables.pages",
        "advance",
        "SELECT company_id,id FROM finance_payables_prepayments WHERE tenant_id=1",
    ),
    page("finance/payables.pages", "setup", BOOKS),
    page(
        "finance/receivables.pages",
        "customer",
        "SELECT company_id,id FROM finance_receivables_customers WHERE tenant_id=1",
    ),
    page(
        "finance/receivables.pages",
        "invoice",
        "SELECT company_id,id FROM finance_receivables_documents WHERE tenant_id=1",
    ),
    page(
        "finance/receivables.pages",
        "receipt",
        "SELECT company_id,id FROM finance_receivables_payments WHERE tenant_id=1",
    ),
    page(
        "finance/receivables.pages",
        "deposit",
        "SELECT company_id,id FROM finance_receivables_prepayments WHERE tenant_id=1",
    ),
    page("finance/receivables.pages", "settings", BOOKS),
    page("finance/reconciliation.pages", "index", BOOKS),
    page(
        "finance/reconciliation.pages",
        "account",
        "SELECT company_id,id FROM finance_reconciliation_bank_accounts WHERE tenant_id=1",
    ),
    page(
        "finance/reconciliation.pages",
        "reconciliation",
        "SELECT company_id,id FROM finance_reconciliation_reconciliations WHERE tenant_id=1",
    ),
    page("finance/fixed_assets.pages", "categories", BOOKS),
    page(
        "finance/fixed_assets.pages",
        "asset",
        "SELECT company_id,id FROM finance_fixed_assets_assets WHERE tenant_id=1",
    ),
    page("finance/sst.pages", "setup", BOOKS),
    page(
        "finance/sst.pages",
        "return",
        "SELECT company_id,id FROM finance_sst_returns WHERE tenant_id=1",
    ),
    page("finance/einvoice.control_pages", "setup", BOOKS),
    page("finance/payroll.pages", "setup", BOOKS),
    page("finance/revaluation.pages", "revaluations", BOOKS),
    page("finance/attachments.pages", "index", BOOKS),
    page(
        "finance/consolidation.pages",
        "groups",
        "SELECT 1::bigint,1::bigint",
    ),
    page(
        "finance/consolidation.pages",
        "eliminations",
        "SELECT 1::bigint,group_id FROM finance_consolidation_books WHERE tenant_id=1",
    ),
    page("finance/reports.pages", "reports", BOOKS),
    page("finance/reports.pages", "budgets", BOOKS),
    page("finance/reports.section-pages", "sections", BOOKS),
];

/// What one page showed over the records of the database.
pub struct Found {
    pub page: &'static Page,
    pub opened: usize,
    pub changes: usize,
    pub refused: usize,
    pub sample: Option<(Value, String)>,
}

/// Opens [`PAGES`] for `user` on every record of the database, working in the
/// record's company. An error that is not a refusal fails the walk.
pub async fn every_page(db: &mut Db, services: &Services, user: i64) -> Outcome<Vec<Found>> {
    let mut found = Vec::new();
    for page in PAGES {
        let records: Vec<(i64, i64)> = db
            .get()
            .await?
            .query(&format!("{} ORDER BY 1,2 LIMIT 60", page.records), &[])
            .await?
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let mut seen = Found {
            page,
            opened: 0,
            changes: 0,
            refused: 0,
            sample: None,
        };
        for (company, id) in records {
            crate::give_desk(db, 1, user, company).await?;
            let scope = reader(db, services, 1, user, Some(company)).await?;
            let mut address = json!({"id": id.to_string()});
            if page.company_in_address {
                address["company"] = json!(company.to_string());
            }
            match panel(db, services, &scope, page.service, page.operation, &address).await? {
                Ok(html) => {
                    seen.opened += 1;
                    let count = changes(&html);
                    if count > 0 && seen.sample.is_none() {
                        seen.sample = Some((address, html.clone()));
                    }
                    seen.changes += count;
                }
                Err(Error::Forbidden | Error::NotFound | Error::Invalid) => seen.refused += 1,
                Err(error) => {
                    return Err(format!("{} {}: {error:?}", page.service, page.operation).into())
                }
            }
        }
        found.push(seen);
    }
    Ok(found)
}
