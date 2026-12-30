//! Single-pass readiness evaluation for creating and issuing a first invoice,
//! plus opt-in standard numbering series defaults for initial setup.
use crate::{
    store::{self, SETUPS},
    Receivables, Result, Setup, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{Account, AccountType, LedgerError};
use bilibi_party::{OrganisationId, PartyId, PersonId};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Whether a prerequisite for invoicing is satisfied, missing, or optional.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
    Missing,
    Optional,
}

/// One prerequisite in the first-invoice setup checklist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessItem {
    pub key: String,
    pub title: String,
    pub status: ReadinessStatus,
    pub detail: String,
    pub href: String,
    pub operation: String,
}

/// Complete invoicing readiness for a company on a given date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvoicingReadiness {
    pub company_id: i64,
    pub as_of: String,
    pub ready: bool,
    pub items: Vec<ReadinessItem>,
    #[serde(default)]
    pub next_fiscal_year: Option<bilibi_finance_ledger::NextYearNotice>,
}

/// Standard numbering series offered for opt-in initial Receivables setup:
/// `(code, name, kind, prefix, number_width)`.
pub(crate) const DEFAULT_SERIES: [(&str, &str, &str, &str, i16); 3] = [
    ("INV", "Invoices", "invoice", "INV-", 5),
    ("CN", "Credit notes", "credit_note", "CN-", 5),
    ("REC", "Receipts", "payment", "REC-", 5),
];

/// Standard series rows to create for kinds that do not yet have an active
/// series and whose code and prefix are unused.
pub(crate) fn missing_default_series(existing: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for (code, name, kind, prefix, width) in DEFAULT_SERIES {
        let has_active_kind = existing
            .iter()
            .any(|s| s["active"] == true && s["kind"] == kind);
        let code_taken = existing.iter().any(|s| {
            s["code"]
                .as_str()
                .is_some_and(|c| c.eq_ignore_ascii_case(code))
        });
        let prefix_taken = existing
            .iter()
            .any(|s| s["prefix"].as_str().is_some_and(|p| p == prefix));
        if !has_active_kind && !code_taken && !prefix_taken {
            out.push(json!({
                "code": code,
                "name": name,
                "kind": kind,
                "prefix": prefix,
                "number_width": width,
                "active": true,
            }));
        }
    }
    out
}

fn item(
    key: &str,
    title: &str,
    status: ReadinessStatus,
    detail: impl Into<String>,
    href: impl Into<String>,
    operation: &str,
) -> ReadinessItem {
    ReadinessItem {
        key: key.into(),
        title: title.into(),
        status,
        detail: detail.into(),
        href: href.into(),
        operation: operation.into(),
    }
}

fn active_postable(accounts: &[Account], id: i64, kind: AccountType) -> bool {
    accounts
        .iter()
        .any(|a| a.id == id && a.active && !a.is_group && a.account_type == kind)
}

impl Receivables {
    /// Evaluates every prerequisite required to create and issue a first
    /// invoice for `company` in one read-only pass (`finance.receivables.view`).
    pub async fn invoicing_readiness(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        as_of: Option<Date>,
    ) -> Result<InvoicingReadiness> {
        let client = db.get().await.map_err(Error::from)?;
        self.invoicing_readiness_on(&**client, scope, company, as_of)
            .await
    }

    /// Authorized readiness check on the caller's connection.
    pub(crate) async fn invoicing_readiness_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        as_of: Option<Date>,
    ) -> Result<InvoicingReadiness> {
        self.authorize_on(client, scope, company, VIEW).await?;
        let tenant = scope.tenant();
        let date = match as_of {
            Some(day) => day,
            None => self.today(client, scope, company).await?,
        };
        let display_date = bilibi_finance_ledger::dates::display(date);
        let book_href = format!("/finance/ledger/books/{company}");
        let accounts_href = "/finance/ledger/accounts";
        let years_href = "/finance/ledger/fiscal-years";
        let settings_href = crate::web::SETTINGS;
        let customers_href = crate::web::CUSTOMERS;

        let mut items = Vec::with_capacity(7);

        // 1. Company book (currency and decimal places).
        let book = match self
            .ledger
            .book_figures_on(client, scope, company, VIEW)
            .await
        {
            Ok(book) => Some(book),
            Err(LedgerError::BookNotOpen) => None,
            Err(other) => return Err(other.into()),
        };
        items.push(match &book {
            Some(b) => item(
                "book",
                "Company book",
                ReadinessStatus::Ready,
                format!(
                    "Open in {} ({} decimal places).",
                    b.currency_code,
                    b.minor_units.get()
                ),
                book_href.clone(),
                "finance.ledger.book.open",
            ),
            None => item(
                "book",
                "Company book",
                ReadinessStatus::Missing,
                "Open the company's book to choose its currency and decimal places.",
                book_href.clone(),
                "finance.ledger.book.open",
            ),
        });

        // 2. Chart of accounts (active postable asset + income accounts).
        let accounts = if book.is_some() {
            self.ledger
                .list_accounts_for_on(client, scope, company, VIEW)
                .await?
        } else {
            Vec::new()
        };
        let has_asset = accounts
            .iter()
            .any(|a| a.active && !a.is_group && a.account_type == AccountType::Asset);
        let has_income = accounts
            .iter()
            .any(|a| a.active && !a.is_group && a.account_type == AccountType::Income);
        items.push(if book.is_none() {
            item(
                "chart_of_accounts",
                "Chart of accounts",
                ReadinessStatus::Missing,
                "Open the company's book first, then apply a starter chart or add asset and income accounts.",
                accounts_href,
                "finance.ledger.chart_template.apply",
            )
        } else if has_asset && has_income {
            item(
                "chart_of_accounts",
                "Chart of accounts",
                ReadinessStatus::Ready,
                "Active asset and income accounts are available.",
                accounts_href,
                "finance.ledger.chart_template.apply",
            )
        } else if accounts.is_empty() {
            item(
                "chart_of_accounts",
                "Chart of accounts",
                ReadinessStatus::Missing,
                "Apply a starter chart or add at least one active asset account and one active income account.",
                accounts_href,
                "finance.ledger.chart_template.apply",
            )
        } else {
            let detail = match (has_asset, has_income) {
                (false, false) => "Add an active asset account and an active income account.",
                (false, true) => "Add an active asset account for trade receivables.",
                (true, false) => "Add an active income account for invoice revenue.",
                (true, true) => unreachable!(),
            };
            item(
                "chart_of_accounts",
                "Chart of accounts",
                ReadinessStatus::Missing,
                detail,
                accounts_href,
                "finance.ledger.account.create",
            )
        });

        // 3. Open accounting period covering the invoice date.
        items.push(if book.is_none() {
            item(
                "open_period",
                "Open accounting period",
                ReadinessStatus::Missing,
                "Open the company's book first, then open a fiscal year covering the invoice date.",
                years_href,
                "finance.ledger.fiscal_year.open",
            )
        } else {
            let period = self
                .ledger
                .posting_period_status_on(client, scope, company, date, VIEW)
                .await?;
            if period.open {
                let detail = if period.controlled {
                    format!("An open period covers {display_date}.")
                } else {
                    "Controlled bookkeeping is off; posting does not require an open period."
                        .into()
                };
                item(
                    "open_period",
                    "Open accounting period",
                    ReadinessStatus::Ready,
                    detail,
                    years_href,
                    "finance.ledger.fiscal_year.open",
                )
            } else {
                let detail = if !period.has_fiscal_years {
                    format!(
                        "Open a fiscal year covering {display_date} so issued invoices can post to the ledger."
                    )
                } else {
                    format!(
                        "{display_date} {}.",
                        period
                            .refusal
                            .as_deref()
                            .unwrap_or("has no open accounting period")
                    )
                };
                item(
                    "open_period",
                    "Open accounting period",
                    ReadinessStatus::Missing,
                    detail,
                    years_href,
                    "finance.ledger.fiscal_year.open",
                )
            }
        });

        // 4. Default receivables accounts (receivable control + default income).
        let setup = store::find(client, SETUPS, tenant, company, None)
            .await?
            .map(store::decode::<Setup>)
            .transpose()?;
        items.push(match &setup {
            None => item(
                "receivables_setup",
                "Default receivables accounts",
                ReadinessStatus::Missing,
                "Choose the default receivable control account and default income account.",
                settings_href,
                "finance.receivables.setup.configure",
            ),
            Some(s) => {
                let receivable_ok =
                    active_postable(&accounts, s.receivable_account_id, AccountType::Asset);
                let income_ok =
                    active_postable(&accounts, s.income_account_id, AccountType::Income);
                match (receivable_ok, income_ok) {
                    (true, true) => item(
                        "receivables_setup",
                        "Default receivables accounts",
                        ReadinessStatus::Ready,
                        "Default receivable control and income accounts are configured.",
                        settings_href,
                        "finance.receivables.setup.configure",
                    ),
                    (false, false) => item(
                        "receivables_setup",
                        "Default receivables accounts",
                        ReadinessStatus::Missing,
                        "The configured receivable control and income accounts are inactive. Choose active accounts.",
                        settings_href,
                        "finance.receivables.setup.configure",
                    ),
                    (false, true) => item(
                        "receivables_setup",
                        "Default receivables accounts",
                        ReadinessStatus::Missing,
                        "The configured receivable control account is inactive. Choose an active asset account.",
                        settings_href,
                        "finance.receivables.setup.configure",
                    ),
                    (true, false) => item(
                        "receivables_setup",
                        "Default receivables accounts",
                        ReadinessStatus::Missing,
                        "The configured default income account is inactive. Choose an active income account.",
                        settings_href,
                        "finance.receivables.setup.configure",
                    ),
                }
            }
        });

        // 5. Active invoice numbering series.
        let active_invoice_series: i64 = client
            .query_opt(
                "SELECT count(*) FROM finance_receivables_series \
                 WHERE tenant_id=$1 AND company_id=$2 AND kind='invoice' AND active",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        items.push(if active_invoice_series > 0 {
            item(
                "invoice_series",
                "Invoice numbering series",
                ReadinessStatus::Ready,
                if active_invoice_series == 1 {
                    "1 active invoice numbering series configured.".into()
                } else {
                    format!("{active_invoice_series} active invoice numbering series configured.")
                },
                settings_href,
                "finance.receivables.series.create",
            )
        } else {
            item(
                "invoice_series",
                "Invoice numbering series",
                ReadinessStatus::Missing,
                "Add an active numbering series for invoices.",
                settings_href,
                "finance.receivables.series.create",
            )
        });

        // 6. At least one active, invoiceable customer (active in Finance and Core).
        let customer_rows = client
            .query(
                "SELECT record_kind, record_id FROM finance_receivables_customers \
                 WHERE tenant_id=$1 AND company_id=$2 AND active ORDER BY id",
                &[&tenant, &company],
            )
            .await?;
        let mut has_invoiceable_customer = false;
        for row in &customer_rows {
            let kind: String = row.get(0);
            let id_text: String = row.get(1);
            let Ok(party_num) = id_text.parse::<i64>() else {
                continue;
            };
            let party_id = match kind.as_str() {
                "company" => OrganisationId::new(party_num)
                    .ok()
                    .map(PartyId::Organisation),
                "person" => PersonId::new(party_num).ok().map(PartyId::Person),
                _ => None,
            };
            if let Some(pid) = party_id {
                if let Ok(identity) = self.parties.party_identity(client, scope, pid).await {
                    if identity.status == "active" {
                        has_invoiceable_customer = true;
                        break;
                    }
                }
            }
        }
        items.push(if has_invoiceable_customer {
            item(
                "customer",
                "Active customer",
                ReadinessStatus::Ready,
                "At least one active customer is ready to invoice.",
                customers_href,
                "finance.receivables.customer.create",
            )
        } else if customer_rows.is_empty() {
            item(
                "customer",
                "Active customer",
                ReadinessStatus::Missing,
                "Choose a customer on the invoice or add one in Customers.",
                customers_href,
                "finance.receivables.customer.create",
            )
        } else {
            item(
                "customer",
                "Active customer",
                ReadinessStatus::Missing,
                "No customer has an active company or contact record. Activate one or add a customer.",
                customers_href,
                "finance.receivables.customer.create",
            )
        });

        // 7. Tax codes (optional — untaxed invoices do not require tax codes).
        let active_tax_codes: i64 = client
            .query_opt(
                "SELECT count(*) FROM finance_receivables_tax_codes \
                 WHERE tenant_id=$1 AND company_id=$2 AND active",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        items.push(if active_tax_codes > 0 {
            item(
                "tax_codes",
                "Tax codes",
                ReadinessStatus::Ready,
                if active_tax_codes == 1 {
                    "1 active tax code configured.".into()
                } else {
                    format!("{active_tax_codes} active tax codes configured.")
                },
                settings_href,
                "finance.receivables.tax_code.create",
            )
        } else {
            item(
                "tax_codes",
                "Tax codes",
                ReadinessStatus::Optional,
                "Optional — add tax codes only if your invoices charge tax.",
                settings_href,
                "finance.receivables.tax_code.create",
            )
        });

        let ready = items.iter().all(|i| i.status != ReadinessStatus::Missing);
        let next_fiscal_year = if book.is_some() {
            self.ledger
                .next_year_notice_on(client, scope, company, Some(date), false, VIEW)
                .await?
        } else {
            None
        };
        Ok(InvoicingReadiness {
            company_id: company,
            as_of: date.to_string(),
            ready,
            items,
            next_fiscal_year,
        })
    }
}
