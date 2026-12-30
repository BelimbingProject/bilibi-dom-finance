//! What a company has set up in Finance and what remains, read through each
//! module's facade (Bilimbi has no counterpart: this is a Bilibi page and
//! contract, `finance.reports.setup.get`).
//!
//! Reports is the one Finance module that depends on every other, so the
//! overview lives here and no module learns of another. Each area reports only
//! what its owner can determine: a module's own setup record exists or it does
//! not. An area with nothing to measure (accountant access)
//! has the state `not_tracked`; it is a link, never a completion claim.
//!
//! The overview works for one company named by the caller, which is the
//! current company on the page and any reachable company for an agent. Every
//! facade call proves its own capability for that company, so an area the
//! person may not read is `no_access`, apart from one that is `not_set_up`.
use crate::{Reports, Result};
use bilibi_database::Db;
use bilibi_finance_ledger::{AccountType, LedgerError, PeriodStatus};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};

/// How far an area is, as its owner can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// The owner holds the records the area needs.
    SetUp,
    /// The owner holds none yet.
    NotSetUp,
    /// Some of what the area needs is there and some is missing.
    Incomplete,
    /// The person may work in the company but may not read this area.
    NoAccess,
    /// The owner could not answer now.
    Unavailable,
    /// There is nothing to measure; the area is only a way to the page.
    NotTracked,
}

/// One area of setup, with where to do it.
#[derive(Clone, Debug, Serialize)]
pub struct SetupArea {
    pub id: &'static str,
    pub name: &'static str,
    pub state: SetupState,
    /// A company can work without it (a module it does not use, a conversion
    /// it does not need).
    pub optional: bool,
    pub summary: String,
    pub path: String,
}

/// A company's setup, area by area, in the order work usually starts.
#[derive(Clone, Debug, Serialize)]
pub struct SetupOverview {
    pub company_id: i64,
    pub areas: Vec<SetupArea>,
    pub required_set_up: Option<usize>,
    pub required_total: Option<usize>,
    pub next_fiscal_year: Option<bilibi_finance_ledger::NextYearNotice>,
}

/// Adds each chart sentence from a module that loads the chart. With none
/// mounted, the summary is unchanged.
fn with_chart_load(summary: impl Into<String>) -> String {
    let mut text = summary.into();
    for note in bilibi_finance_ledger::chart_load_notes() {
        text.push(' ');
        text.push_str(note.line);
    }
    text
}

fn area(
    id: &'static str,
    name: &'static str,
    optional: bool,
    path: impl Into<String>,
    state: SetupState,
    summary: impl Into<String>,
) -> SetupArea {
    SetupArea {
        id,
        name,
        state,
        optional,
        summary: summary.into(),
        path: path.into(),
    }
}

/// Words a person reads for a read the area's owner refused.
const NO_ACCESS: &str = "You can work in this company but may not read this setup.";
const UNAVAILABLE: &str = "This setup could not be read. Try again.";

/// Sorts a facade answer into an area. `missing` says which error means the
/// owner holds nothing yet, `denied` which means the reader may not know.
fn read<T, E>(
    result: std::result::Result<T, E>,
    denied: impl Fn(&E) -> bool,
    missing: impl Fn(&E) -> bool,
) -> std::result::Result<Option<T>, SetupState> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if denied(&error) => Err(SetupState::NoAccess),
        Err(error) if missing(&error) => Ok(None),
        Err(_) => Err(SetupState::Unavailable),
    }
}

fn failed(state: SetupState) -> String {
    match state {
        SetupState::NoAccess => NO_ACCESS.to_owned(),
        _ => UNAVAILABLE.to_owned(),
    }
}

impl Reports {
    /// The setup of `company_id` (`finance.ledger.view` and the view or
    /// settings capability of each area).
    pub async fn setup_overview(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<SetupOverview> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        self.setup_overview_on(&**client, scope, company_id).await
    }

    pub(crate) async fn setup_overview_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<SetupOverview> {
        let s = &self.sources;
        let mut areas = Vec::new();
        // The page that opens this company's book. `next` returns to setup.
        let open_book = format!("/finance/ledger/books/{company_id}?next=/finance/setup");
        let book_page = format!("/finance/ledger/books/{company_id}");

        // The book decides what the next three can say.
        let book = read(
            self.ledger.get_book_on(client, scope, company_id).await,
            |e| matches!(e, LedgerError::Unauthorized | LedgerError::CompanyNotFound),
            |e| matches!(e, LedgerError::BookNotOpen),
        );
        let book_open = matches!(book, Ok(Some(_)));
        areas.push(match &book {
            Ok(Some(book)) => area(
                "book",
                "Book",
                false,
                book_page.clone(),
                SetupState::SetUp,
                format!(
                    "{} · {} decimal places",
                    book.currency_code,
                    book.minor_units.get()
                ),
            ),
            Ok(None) => area(
                "book",
                "Book",
                false,
                open_book.clone(),
                SetupState::NotSetUp,
                "Choose a currency and decimal places.",
            ),
            Err(state) => area(
                "book",
                "Book",
                false,
                open_book.clone(),
                *state,
                failed(*state),
            ),
        });

        let blocked = |id, name| {
            area(
                id,
                name,
                false,
                open_book.clone(),
                SetupState::NotSetUp,
                "Open the book first.",
            )
        };
        let next_fiscal_year = if book_open {
            self.ledger
                .next_year_notice_on(
                    client,
                    scope,
                    company_id,
                    None,
                    false,
                    bilibi_finance_ledger::VIEW,
                )
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        areas.push(if !book_open {
            match &book {
                Err(state) => area(
                    "chart",
                    "Chart of accounts",
                    false,
                    open_book.clone(),
                    *state,
                    failed(*state),
                ),
                _ => blocked("chart", "Chart of accounts"),
            }
        } else {
            match read(
                self.ledger.list_accounts_on(client, scope, company_id).await,
                |e| matches!(e, LedgerError::Unauthorized),
                |_| false,
            ) {
                Ok(Some(accounts)) if accounts.is_empty() => area(
                    "chart",
                    "Chart of accounts",
                    false,
                    "/finance/ledger/accounts",
                    SetupState::NotSetUp,
                    with_chart_load("Add accounts or apply a starter chart."),
                ),
                Ok(Some(accounts)) => {
                    let active = accounts.iter().filter(|a| a.active).count();
                    let retained = accounts
                        .iter()
                        .any(|a| a.active && a.account_type == AccountType::Equity && a.retained_earnings);
                    area(
                        "chart",
                        "Chart of accounts",
                        false,
                        "/finance/ledger/accounts",
                        // Year-end closing needs the designation; until then
                        // the chart is usable but not complete.
                        if retained {
                            SetupState::SetUp
                        } else {
                            SetupState::Incomplete
                        },
                        with_chart_load(format!(
                            "{} accounts, {active} active. {}",
                            accounts.len(),
                            if retained {
                                "A retained-earnings account is designated."
                            } else {
                                "No retained-earnings account is designated; closing a fiscal year needs one."
                            }
                        )),
                    )
                }
                Ok(None) => unreachable!("`missing` is never true for the chart"),
                Err(state) => area(
                    "chart",
                    "Chart of accounts",
                    false,
                    "/finance/ledger/accounts",
                    state,
                    failed(state),
                ),
            }
        });

        areas.push(if !book_open {
            match &book {
                Err(state) => area(
                    "fiscal-years",
                    "Fiscal years",
                    false,
                    open_book.clone(),
                    *state,
                    failed(*state),
                ),
                _ => blocked("fiscal-years", "Fiscal years"),
            }
        } else {
            match read(
                self.ledger.list_fiscal_years_on(client, scope, company_id).await,
                |e| matches!(e, LedgerError::Unauthorized),
                |_| false,
            ) {
                Ok(Some(years)) => match years.last() {
                    None => area(
                        "fiscal-years",
                        "Fiscal years",
                        false,
                        "/finance/ledger/fiscal-years",
                        SetupState::NotSetUp,
                        "No fiscal year is open. A company posts only into a period of an open fiscal year.",
                    ),
                    Some(latest) => {
                        let open = years
                            .iter()
                            .flat_map(|y| y.periods.iter())
                            .filter(|p| p.status == PeriodStatus::Open)
                            .count();
                        area(
                            "fiscal-years",
                            "Fiscal years",
                            false,
                            "/finance/ledger/fiscal-years",
                            if open == 0 {
                                SetupState::Incomplete
                            } else {
                                SetupState::SetUp
                            },
                            format!(
                                "{} fiscal {}; the latest runs {} to {}. {open} open {}.{}",
                                years.len(),
                                if years.len() == 1 { "year" } else { "years" },
                                bilibi_finance_ledger::dates::display(latest.start_date),
                                bilibi_finance_ledger::dates::display(latest.end_date),
                                if open == 1 { "period" } else { "periods" },
                                if open == 0 {
                                    " No period is open, so nothing can be posted; open the next fiscal year."
                                } else {
                                    ""
                                }
                            ),
                        )
                    }
                },
                Ok(None) => unreachable!("`missing` is never true for the fiscal years"),
                Err(state) => area(
                    "fiscal-years",
                    "Fiscal years",
                    false,
                    "/finance/ledger/fiscal-years",
                    state,
                    failed(state),
                ),
            }
        });

        // Journals already has a Bookkeeping menu item. Setup links to it, and
        // the closed book goes to the page that opens it.
        areas.push(if book_open {
            area(
                "journals",
                "Journals",
                true,
                "/finance/ledger/journals",
                SetupState::NotTracked,
                "Record a journal entry.",
            )
        } else {
            area(
                "journals",
                "Journals",
                true,
                "/finance/ledger/journals",
                SetupState::NotTracked,
                "Open the book first.",
            )
        });

        // Controls start on for a new book: a measured fact, not a to-do.
        let controls = async {
            let controlled = self
                .ledger
                .get_controlled_bookkeeping_on(client, scope, company_id)
                .await;
            let duties = self
                .ledger
                .get_duty_separation_on(client, scope, company_id)
                .await;
            (controlled, duties)
        }
        .await;
        areas.push(match controls {
            _ if matches!(book, Ok(None)) => area(
                "controls",
                "Bookkeeping controls",
                true,
                book_page.clone(),
                SetupState::NotTracked,
                "Open the book to set approval and posting rules.",
            ),
            (Ok(controlled), Ok(duties)) => area(
                "controls",
                "Bookkeeping controls",
                true,
                book_page.clone(),
                SetupState::SetUp,
                format!(
                    "Controlled bookkeeping is {}. {}",
                    if controlled.controlled { "on" } else { "off" },
                    if duties.required {
                        "A second person must approve bills and payments."
                    } else {
                        "Approvers can approve their own bills and payments."
                    }
                ),
            ),
            (Err(LedgerError::Unauthorized), _) | (_, Err(LedgerError::Unauthorized)) => area(
                "controls",
                "Bookkeeping controls",
                true,
                book_page.clone(),
                SetupState::NoAccess,
                NO_ACCESS,
            ),
            _ => area(
                "controls",
                "Bookkeeping controls",
                true,
                book_page.clone(),
                SetupState::Unavailable,
                UNAVAILABLE,
            ),
        });

        let (state, summary) = match read(
            self.ledger
                .opening_progress_on(client, scope, company_id)
                .await,
            |e| matches!(e, LedgerError::Unauthorized),
            |_| false,
        ) {
            Ok(Some(Some(opening))) => {
                use bilibi_finance_ledger::JournalStatus;
                let (state, status) = match (opening.status, opening.reversed_by_entry_id) {
                    (_, Some(_)) => (SetupState::Incomplete, "was posted and has been reversed"),
                    (JournalStatus::Approved | JournalStatus::Posted, _) => {
                        (SetupState::SetUp, "is posted")
                    }
                    (JournalStatus::Submitted, _) => {
                        (SetupState::Incomplete, "is awaiting approval")
                    }
                    (JournalStatus::Rejected, _) => (SetupState::Incomplete, "was rejected"),
                    (JournalStatus::Withdrawn, _) => (SetupState::Incomplete, "was withdrawn"),
                };
                (state, format!("Opening journal {} dated {} {status}. Import unpaid invoices, bills and assets separately.", opening.journal_number, bilibi_finance_ledger::dates::display(opening.conversion_date)))
            }
            Ok(Some(None)) => (
                SetupState::NotSetUp,
                "Enter balances only if you are moving existing books here.".into(),
            ),
            Err(state) => (state, failed(state)),
            Ok(None) => unreachable!("`missing` is never true for opening balances"),
        };
        areas.push(area(
            "opening-balances",
            "Opening balances",
            true,
            "/finance/ledger/opening-balances",
            state,
            summary,
        ));

        areas.push(
            match read(
                s.receivables.get_setup_on(client, scope, company_id).await,
                |e| matches!(e, bilibi_finance_receivables::ReceivableError::Unauthorized),
                |e| {
                    matches!(
                        e,
                        bilibi_finance_receivables::ReceivableError::NotConfigured
                    )
                },
            ) {
                Ok(Some(_)) => area(
                    "receivables",
                    "Receivables",
                    true,
                    "/finance/receivables/settings",
                    SetupState::SetUp,
                    "The receivable control and income accounts are chosen.",
                ),
                Ok(None) => area(
                    "receivables",
                    "Receivables",
                    true,
                    "/finance/receivables/settings",
                    SetupState::NotSetUp,
                    "Choose the receivable control and income accounts before issuing an invoice.",
                ),
                Err(state) => area(
                    "receivables",
                    "Receivables",
                    true,
                    "/finance/receivables/settings",
                    state,
                    failed(state),
                ),
            },
        );
        match s
            .receivables
            .list_series_on(client, scope, company_id)
            .await
        {
            Ok(series) => {
                let active = |kind: &str| series.iter().any(|row| row.active && row.kind == kind);
                let ready = active("invoice") && active("credit_note") && active("payment");
                let any = series.iter().any(|row| row.active);
                areas.push(area(
                    "receivables-series",
                    "Numbering series",
                    false,
                    "/finance/receivables/settings",
                    if ready {
                        SetupState::SetUp
                    } else if any {
                        SetupState::Incomplete
                    } else {
                        SetupState::NotSetUp
                    },
                    if ready {
                        format!("{} active series.", series.iter().filter(|row| row.active).count())
                    } else if any {
                        "Invoices, credit notes and receipts each need one.".to_owned()
                    } else {
                        "No numbering series yet. Invoices, credit notes and receipts each need one."
                            .to_owned()
                    },
                ));
            }
            Err(bilibi_finance_receivables::ReceivableError::Unauthorized) => areas.push(area(
                "receivables-series",
                "Numbering series",
                false,
                "/finance/receivables/settings",
                SetupState::NoAccess,
                NO_ACCESS,
            )),
            Err(_) => areas.push(area(
                "receivables-series",
                "Numbering series",
                false,
                "/finance/receivables/settings",
                SetupState::Unavailable,
                UNAVAILABLE,
            )),
        }

        areas.push(
            match read(
                s.payables.get_settings_on(client, scope, company_id).await,
                |e| matches!(e, bilibi_finance_payables::PayablesError::Unauthorized),
                |e| {
                    matches!(
                        e,
                        bilibi_finance_payables::PayablesError::PayablesNotConfigured
                    )
                },
            ) {
                Ok(Some(_)) => area(
                    "payables",
                    "Payables",
                    true,
                    "/finance/payables/setup",
                    SetupState::SetUp,
                    "The payable control account is chosen.",
                ),
                Ok(None) => area(
                    "payables",
                    "Payables",
                    true,
                    "/finance/payables/setup",
                    SetupState::NotSetUp,
                    "Choose the payable control account before approving a bill.",
                ),
                Err(state) => area(
                    "payables",
                    "Payables",
                    true,
                    "/finance/payables/setup",
                    state,
                    failed(state),
                ),
            },
        );

        areas.push(
            match read(
                s.sst.list_registrations_on(client, scope, company_id).await,
                |e| matches!(e, bilibi_finance_sst::SstError::Unauthorized),
                |_| false,
            ) {
                Ok(Some(registrations)) if registrations.is_empty() => area(
                    "tax",
                    "Sales and service tax",
                    true,
                    "/finance/sst/setup",
                    SetupState::NotSetUp,
                    "No SST registration is recorded. Skip this if the company is not registered.",
                ),
                Ok(Some(registrations)) => area(
                    "tax",
                    "Sales and service tax",
                    true,
                    "/finance/sst/setup",
                    SetupState::SetUp,
                    format!(
                        "{} {} recorded.",
                        registrations.len(),
                        if registrations.len() == 1 {
                            "registration"
                        } else {
                            "registrations"
                        }
                    ),
                ),
                Ok(None) => unreachable!("`missing` is never true for registrations"),
                Err(state) => area(
                    "tax",
                    "Sales and service tax",
                    true,
                    "/finance/sst/setup",
                    state,
                    failed(state),
                ),
            },
        );

        areas.push(
            match read(
                s.einvoice.setup_on(client, scope, company_id).await,
                |e| matches!(e, bilibi_finance_einvoice::EinvoiceError::Unauthorized),
                |_| false,
            ) {
                Ok(Some(setup)) => {
                    let mut lacking: Vec<&str> = Vec::new();
                    if !setup.client_id_set {
                        lacking.push("client ID");
                    }
                    if !setup.client_secret_set {
                        lacking.push("client secret");
                    }
                    if !setup.certificate_set {
                        lacking.push("signing certificate");
                    }
                    if !setup.private_key_set {
                        lacking.push("private key");
                    }
                    if !setup.supplier_missing.is_empty() {
                        lacking.push("supplier profile");
                    }
                    let state = if lacking.is_empty() {
                        SetupState::SetUp
                    } else if lacking.len() == 5 {
                        SetupState::NotSetUp
                    } else {
                        SetupState::Incomplete
                    };
                    area(
                        "einvoice",
                        "E-invoicing",
                        true,
                        "/finance/einvoice/setup",
                        state,
                        if lacking.is_empty() {
                            format!("Ready for the {} environment.", setup.environment)
                        } else {
                            format!("Still needed: {}.", lacking.join(", "))
                        },
                    )
                }
                Ok(None) => unreachable!("`missing` is never true for e-invoicing"),
                Err(state) => area(
                    "einvoice",
                    "E-invoicing",
                    true,
                    "/finance/einvoice/setup",
                    state,
                    failed(state),
                ),
            },
        );

        areas.push(
            match read(
                s.reconciliation
                    .list_bank_accounts_on(client, scope, company_id)
                    .await,
                |e| {
                    matches!(
                        e,
                        bilibi_finance_reconciliation::ReconciliationError::Unauthorized
                    )
                },
                |_| false,
            ) {
                Ok(Some(accounts)) if accounts.is_empty() => area(
                    "bank",
                    "Bank reconciliation",
                    true,
                    "/finance/reconciliation",
                    SetupState::NotSetUp,
                    "No bank account is linked to a ledger account.",
                ),
                Ok(Some(accounts)) => area(
                    "bank",
                    "Bank reconciliation",
                    true,
                    "/finance/reconciliation",
                    SetupState::SetUp,
                    format!(
                        "{} bank {} linked.",
                        accounts.len(),
                        if accounts.len() == 1 {
                            "account"
                        } else {
                            "accounts"
                        }
                    ),
                ),
                Ok(None) => unreachable!("`missing` is never true for bank accounts"),
                Err(state) => area(
                    "bank",
                    "Bank reconciliation",
                    true,
                    "/finance/reconciliation",
                    state,
                    failed(state),
                ),
            },
        );

        areas.push(
            match read(
                s.payroll.get_settings_on(client, scope, company_id).await,
                |e| matches!(e, bilibi_finance_payroll::PayrollError::Unauthorized),
                |e| {
                    matches!(
                        e,
                        bilibi_finance_payroll::PayrollError::PayrollNotConfigured
                    )
                },
            ) {
                Ok(Some(_)) => area(
                    "payroll",
                    "Payroll settings",
                    true,
                    "/finance/payroll/setup",
                    SetupState::SetUp,
                    "The posting accounts are chosen.",
                ),
                Ok(None) => area(
                    "payroll",
                    "Payroll settings",
                    true,
                    "/finance/payroll/setup",
                    SetupState::NotSetUp,
                    "Choose the posting accounts before payroll can post.",
                ),
                Err(state) => area(
                    "payroll",
                    "Payroll settings",
                    true,
                    "/finance/payroll/setup",
                    state,
                    failed(state),
                ),
            },
        );

        areas.push(
            match read(
                s.fixed_assets
                    .list_categories_on(client, scope, company_id)
                    .await,
                |e| {
                    matches!(
                        e,
                        bilibi_finance_fixed_assets::FixedAssetsError::Unauthorized
                    )
                },
                |_| false,
            ) {
                Ok(Some(categories)) if categories.is_empty() => area(
                    "fixed-assets",
                    "Fixed assets",
                    true,
                    "/finance/fixed-assets/categories",
                    SetupState::NotSetUp,
                    "No asset category is defined.",
                ),
                Ok(Some(categories)) => area(
                    "fixed-assets",
                    "Fixed assets",
                    true,
                    "/finance/fixed-assets/categories",
                    SetupState::SetUp,
                    format!(
                        "{} asset {} defined.",
                        categories.len(),
                        if categories.len() == 1 {
                            "category"
                        } else {
                            "categories"
                        }
                    ),
                ),
                Ok(None) => unreachable!("`missing` is never true for asset categories"),
                Err(state) => area(
                    "fixed-assets",
                    "Fixed assets",
                    true,
                    "/finance/fixed-assets/categories",
                    state,
                    failed(state),
                ),
            },
        );

        areas.push(area(
            "accountant-access",
            "Accountant access",
            true,
            "/users/invite",
            SetupState::NotTracked,
            "Give your accountant access.",
        ));

        // A count is shown only when it is true: every required area the
        // reader can see was read. An area they may not read cannot be a step
        // for them, so it stays listed as no access without blocking the count
        // (a Ledger-only reader still reaches Finance Home).
        let required: Vec<&SetupArea> = areas
            .iter()
            .filter(|a| !a.optional && a.state != SetupState::NoAccess)
            .collect();
        let readable = required.iter().all(|a| {
            matches!(
                a.state,
                SetupState::SetUp | SetupState::NotSetUp | SetupState::Incomplete
            )
        });
        let (required_set_up, required_total) = if readable {
            (
                Some(
                    required
                        .iter()
                        .filter(|a| a.state == SetupState::SetUp)
                        .count(),
                ),
                Some(required.len()),
            )
        } else {
            (None, None)
        };
        Ok(SetupOverview {
            company_id,
            areas,
            required_set_up,
            required_total,
            next_fiscal_year,
        })
    }
}
