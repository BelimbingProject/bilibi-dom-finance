//! Bilimbi Einvoice.Web.{ConsolidationLive,ReconciliationLive,SetupLive}
//! at 4abfaf829321f8540581d833752a086b21b45ba9. Reads and connection testing
//! use the facade while control writes run through `PageContracts`; page state
//! retains exactly the candidates shown at load.
use crate::{
    Authority, Candidates, CertificateSetup, DocumentSummary, Einvoice, EinvoiceError,
    LoginOutcome, Reconciliation, Setup, ISSUE, SETTINGS, SUBMIT,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, DisplayPolicy, Format, Precision};
use bilibi_finance_ledger::POST_ENTRIES;
use bilibi_locale::Locales;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    forms::{Field, InputKind},
    lists::RecordLink,
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, Badge, BadgeKind, BuiltinColumn, Button, Card, EmptyState, Fact, Facts, FlashMap,
    FlexRow, FlexTable, Header, Html, IconButton, ListColumns, ListSpec, ListState, PageVariant,
    SectionHeading, StatusKind, TableEmpty, NO_FLASH,
};
use jiff::{civil::Date, Timestamp};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

pub(crate) const SERVICE: &str = "finance/einvoice.control_pages";

#[derive(Clone)]
pub(crate) struct Pages {
    pub einvoice: Arc<Einvoice>,
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
}

struct State {
    pages: Pages,
    operation: &'static str,
    framed: bool,
    month: Date,
    month_control_revision: u64,
    code_number: String,
    candidates: Option<Candidates>,
    reconciliation: Option<Reconciliation>,
    setup: Option<Setup>,
    posting: super::posting_accounts::PostingAccounts,
    columns: Vec<ListColumns>,
    list: ListState,
    flash: Option<(StatusKind, String)>,
    redirect: Option<String>,
}

impl State {
    fn new(pages: Pages, request: &PageRequest<'_, Scope>) -> Result<Self> {
        let tables: &[(&str, &[(&str, &str)])] = match request.operation {
            "consolidation" => &[
                (
                    "einvoice-consolidation-candidates-table",
                    &[
                        ("number", "Number"),
                        ("issued", "Issued"),
                        ("buyer", "Buyer"),
                        ("status", "Status"),
                        ("payable", "Total"),
                    ],
                ),
                (
                    "einvoice-consolidation-refused-table",
                    &[("number", "Number"), ("payable", "Total"), ("why", "Why")],
                ),
            ],
            "reconciliation" => &[
                (
                    "einvoice-unposted-table",
                    &[
                        ("number", "Number"),
                        ("type", "Type"),
                        ("payable", "Total"),
                        ("reason", "Last failure"),
                    ],
                ),
                (
                    "einvoice-unreversed-table",
                    &[
                        ("number", "Number"),
                        ("status", "Status"),
                        ("entry", "Entry"),
                        ("reason", "Last failure"),
                    ],
                ),
            ],
            "setup" => &[],
            _ => return Err(Error::NotFound),
        };
        let columns = tables
            .iter()
            .map(|(id, fields)| {
                ListColumns::mount(
                    id,
                    fields
                        .iter()
                        .map(|(key, label)| {
                            let column = BuiltinColumn::new(key, label);
                            if request.operation == "consolidation" && *key == "payable" {
                                column.right()
                            } else {
                                column
                            }
                        })
                        .collect(),
                )
                .map_err(|_| Error::Internal)
            })
            .collect::<Result<Vec<_>>>()?;
        // Bilimbi has no sort, filters or paging on these bounded facade reads.
        let spec = ListSpec {
            omit_defaults: true,
            ..ListSpec::default()
        }
        .shared()
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            pages,
            operation: request.operation,
            framed: request.framed,
            month: month(request.query.get("month").map(String::as_str)),
            month_control_revision: 0,
            code_number: String::new(),
            candidates: None,
            reconciliation: None,
            setup: None,
            posting: Default::default(),
            columns,
            list: ListState::parse(request.query, spec).map_err(|_| Error::Internal)?,
            flash: None,
            redirect: None,
        })
    }

    async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let company = company(scope)?;
        match self.operation {
            "consolidation" => {
                self.candidates = self
                    .pages
                    .einvoice
                    .consolidation_candidates(db, scope, company, self.month, Timestamp::now())
                    .await
                    .ok()
            }
            "reconciliation" => {
                self.reconciliation = self
                    .pages
                    .einvoice
                    .reconciliation(db, scope, company)
                    .await
                    .ok()
            }
            "setup" => {
                self.setup = self.pages.einvoice.setup(db, scope, company).await.ok();
                self.posting
                    .load(db, &self.pages.einvoice, scope, company)
                    .await;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let client = db.get().await?;
        Ok(
            crate::authorize(&**client, scope, company(scope)?, capability)
                .await
                .is_ok(),
        )
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let event = value["type"].as_str().unwrap_or_default();
        if let Some(index) = event
            .strip_prefix("grid_")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if let Some(columns) = self.columns.get_mut(index) {
                columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            return Ok(());
        }
        if event == "clear-flash" {
            super::messages::clear_flash(&mut self.flash, value);
            return Ok(());
        }
        let company = company(scope)?;
        match (self.operation, event) {
            ("consolidation", "month") => {
                self.month = month(value["month"].as_str());
                self.load(db, scope).await?;
            }
            ("consolidation", "issue_change") => {
                self.code_number = issue_number(value);
            }
            ("consolidation", "issue") => {
                self.code_number = issue_number(value);
                if !self.allowed(db, scope, ISSUE).await? {
                    self.flash =
                        Some((StatusKind::Error, issue_error(&EinvoiceError::Unauthorized)));
                    self.load(db, scope).await?;
                } else if let Some(candidates) =
                    self.candidates.as_ref().filter(|c| !c.documents.is_empty())
                {
                    let call = bilibi_agent_api::page::Call {
                        scope,
                        credential,
                        service: SERVICE,
                        event: "issue",
                        contract: "finance.einvoice.consolidation.issue",
                    };
                    let doc_ids: Vec<i64> = candidates.documents.iter().map(|d| d.id).collect();
                    match self
                        .pages
                        .contracts
                        .submit(
                            db,
                            &call,
                            serde_json::json!({
                                "company_id": company,
                                "month": self.month.strftime("%Y-%m").to_string(),
                                "code_number": self.code_number,
                                "document_ids": doc_ids,
                            }),
                        )
                        .await
                    {
                        Ok(answer) => {
                            let record = &answer["result"]["record"];
                            let doc_id = record["id"].as_i64().ok_or(Error::Internal)?;
                            let code_number = record["code_number"].as_str().unwrap_or("");
                            self.flash = Some((
                                StatusKind::Success,
                                format!("Consolidated document {code_number} issued."),
                            ));
                            self.redirect = Some(format!("/finance/einvoice/documents/{doc_id}"));
                        }
                        Err(error) => {
                            self.flash = Some((StatusKind::Error, issue_contract_error(error)?));
                            self.load(db, scope).await?;
                        }
                    }
                } else {
                    self.flash = Some((
                        StatusKind::Error,
                        issue_error(&EinvoiceError::NothingToConsolidate),
                    ));
                    self.load(db, scope).await?;
                }
            }
            ("reconciliation", "retry_posting" | "retry_reversal") => {
                let id = params::positive_id(value["id"].as_str()).unwrap_or(0);
                let posting = event == "retry_posting";
                if !self.allowed(db, scope, SUBMIT).await?
                    || !self.allowed(db, scope, POST_ENTRIES).await?
                {
                    self.flash =
                        Some((StatusKind::Error, retry_error(&EinvoiceError::Unauthorized)));
                } else if id == 0 {
                    self.flash = Some((
                        StatusKind::Error,
                        retry_error(&EinvoiceError::DocumentNotFound),
                    ));
                } else {
                    let call = bilibi_agent_api::page::Call {
                        scope,
                        credential,
                        service: SERVICE,
                        event,
                        contract: if posting {
                            "finance.einvoice.posting.retry"
                        } else {
                            "finance.einvoice.reversal.retry"
                        },
                    };
                    self.flash = Some(
                        match self
                            .pages
                            .contracts
                            .submit(
                                db,
                                &call,
                                serde_json::json!({
                                    "company_id": company,
                                    "document_id": id,
                                }),
                            )
                            .await
                        {
                            Ok(_) => (
                                StatusKind::Success,
                                if posting {
                                    "The entry was posted."
                                } else {
                                    "The entry was reversed."
                                }
                                .into(),
                            ),
                            Err(error) => (StatusKind::Error, retry_contract_error(error)?),
                        },
                    );
                }
                self.load(db, scope).await?;
            }
            ("setup", super::posting_accounts::SAVE) => {
                // Without the grant the page shows no setup to put a refusal
                // beside, so the page itself says it.
                if self.allowed(db, scope, SETTINGS).await? {
                    self.posting
                        .save(db, &self.pages.contracts, scope, credential, company, value)
                        .await?;
                } else {
                    self.flash = Some((
                        StatusKind::Error,
                        "Nothing was changed: you do not have permission to manage e-invoice settings."
                            .into(),
                    ));
                }
                self.load(db, scope).await?;
            }
            ("setup", "test_connection") => {
                let environment = self.setup.as_ref().map_or("", |s| s.environment.as_str());
                self.flash = Some(if !self.allowed(db, scope, SETTINGS).await? {
                    (
                        StatusKind::Error,
                        connection_error(&EinvoiceError::Unauthorized).into(),
                    )
                } else {
                    match self
                        .pages
                        .einvoice
                        .test_connection(db, scope, company)
                        .await
                    {
                        Ok(LoginOutcome::Succeeded) => (
                            StatusKind::Info,
                            format!(
                                "Connected: the authority accepted the {environment} credentials."
                            ),
                        ),
                        Ok(outcome) => (StatusKind::Error, connection_outcome(outcome)),
                        Err(error) => (StatusKind::Error, connection_error(&error).into()),
                    }
                });
                self.load(db, scope).await?;
            }
            _ => (),
        }
        Ok(())
    }

    async fn render(&self, db: &Db, scope: &Scope) -> Result<String> {
        let display = {
            let client = db.get().await?;
            let locale = self
                .pages
                .locales
                .resolve(&**client, scope, None)
                .await?
                .locale;
            self.pages
                .display
                .display(&**client, scope, None, locale)
                .await?
        };
        let (title, subtitle) = match self.operation {
            "consolidation" => (
                "E-invoice consolidation",
                "Send one e-invoice for the sales in a month where the buyer did not ask for an e-invoice.",
            ),
            "reconciliation" => (
                "E-invoices not in the books",
                // The two sections say what the page holds.
                "",
            ),
            _ => (
                "E-invoice settings",
                "Credentials, certificate, supplier profile and posting accounts for this company.",
            ),
        };
        let page_id = format!("einvoice-{}", self.operation);
        let setup = self.operation == "setup";
        // Each setup card links to its own settings. The header stays clear of
        // the whole e-invoice list.
        let mut parts = vec![render(Header {
            title: Html::text(title),
            title_actions: bilibi_ui::Html::EMPTY,
            subtitle,
            actions: if setup {
                Html::EMPTY
            } else {
                render(Button {
                    id: if self.operation == "consolidation" {
                        "einvoice-consolidation-documents"
                    } else {
                        "einvoice-reconciliation-documents"
                    },
                    href: "/finance/einvoice/documents",
                    body: Html::text("E-invoices"),
                    ..Button::default()
                })?
            },
        })?];
        match self.operation {
            "consolidation" => parts.extend(self.consolidation(db, scope, &display).await?),
            "reconciliation" => parts.extend(self.reconciliation(db, scope).await?),
            _ => parts.extend(self.setup(&display, scope)?),
        }
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            match kind {
                StatusKind::Info => flash.info = text,
                StatusKind::Success => flash.success = text,
                StatusKind::Warning => flash.warning = text,
                StatusKind::Error => flash.error = text,
            }
        }
        PageView {
            page_id: &page_id,
            variant: if setup {
                PageVariant::Detail
            } else {
                PageVariant::List
            },
            flash,
            parts,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    async fn consolidation(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        display: &DisplayContext,
    ) -> Result<Vec<Html>> {
        let mut parts = vec![render(ConsolidationForm {
            issue: false,
            month_control_revision: self.month_control_revision,
            field: Field::named("month")
                .id("einvoice-consolidation-month-input")
                .label("Month")
                .kind(InputKind::Month)
                .value(self.month.strftime("%Y-%m").to_string()),
        })?];
        let Some(c) = &self.candidates else {
            parts.push(unavailable(
                "consolidation",
                "Consolidation unavailable",
                "This company's documents cannot be read with your current access.",
            )?);
            return Ok(parts);
        };
        // The month and the deadline as calendar days in the authority's
        // own calendar, never as instants in another zone.
        let covered = format!(
            "1–{} {}",
            c.month.days_in_month(),
            bilibi_finance_ledger::dates::month(c.month)
        );
        let last_day = bilibi_finance_ledger::dates::display(
            Einvoice::authority().consolidation_last_day(c.month),
        );
        let deadline = if c.open {
            (
                "einvoice-consolidation-open",
                format!("Send it by {last_day}."),
            )
        } else if jiff::Timestamp::now() < c.until {
            (
                "einvoice-consolidation-closed",
                format!("You can send it after the month ends, until {last_day}."),
            )
        } else {
            (
                "einvoice-consolidation-closed",
                format!("The deadline passed on {last_day}."),
            )
        };
        let deadline = render(Deadline {
            deadline_id: deadline.0,
            text: &deadline.1,
        })?;
        let mut body = facts(
            "einvoice-consolidation-facts",
            vec![
                ("Covers", Html::text(&covered)),
                ("Deadline", deadline),
                ("Environment", Html::text(&super::sentence(&c.environment))),
                ("Documents", Html::text(&c.documents.len().to_string())),
                (
                    "Tax exclusive",
                    Html::text(&bilibi_finance_ledger::Money::display_decimal(
                        c.line_extension_amount,
                        None,
                    )),
                ),
                (
                    "Tax",
                    Html::text(&bilibi_finance_ledger::Money::display_decimal(
                        c.tax_amount,
                        None,
                    )),
                ),
                (
                    "Total",
                    Html::text(&bilibi_finance_ledger::Money::display_decimal(
                        c.payable_amount,
                        None,
                    )),
                ),
            ],
        )?;
        if c.open && !c.documents.is_empty() && self.allowed(db, scope, ISSUE).await? {
            body.push(&render(ConsolidationForm {
                issue: true,
                month_control_revision: self.month_control_revision,
                field: Field::in_form("issue", "code_number")
                    .id("einvoice-consolidation-code-number")
                    .label("Number of the consolidated document")
                    .value(&self.code_number)
                    .required()
                    .attr("maxlength", "50"),
            })?);
        }
        parts.push(section(
            "einvoice-consolidation-summary",
            "Deadline and totals",
            "",
            false,
            body,
        )?);
        let rows = c
            .documents
            .iter()
            .map(|d| {
                let id = format!("einvoice-candidate-{}", d.id);
                let mut row = document_row(d, &id, self.framed)?;
                row = row
                    .slot(
                        "issued",
                        instant(
                            &format!("einvoice-candidate-issued-{}", d.id),
                            d.issued_at,
                            display,
                        )?,
                    )
                    .slot(
                        "buyer",
                        Html::text(d.counterparty_name.as_deref().unwrap_or_default()),
                    );
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        parts.push(section(
            "einvoice-consolidation-candidates",
            "Documents it would cover",
            "",
            true,
            self.table(
                0,
                rows,
                "Documents it would cover",
                "No document of this month is waiting to be consolidated.",
                false,
            )?,
        )?);
        if !c.refused.is_empty() {
            let rows = c
                .refused
                .iter()
                .map(|r| {
                    Ok(document_row(
                        &r.document,
                        &format!("einvoice-refused-{}", r.document.id),
                        self.framed,
                    )?
                    .slot("why", Html::text(&format!("It {}.", r.reason))))
                })
                .collect::<Result<Vec<_>>>()?;
            parts.push(section(
                "einvoice-consolidation-refused",
                "Documents that need an individual e-invoice",
                "",
                true,
                self.table(
                    1,
                    rows,
                    "Documents that need an individual e-invoice",
                    "",
                    false,
                )?,
            )?);
        }
        Ok(parts)
    }

    async fn reconciliation(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<Vec<Html>> {
        let Some(reconciliation) = &self.reconciliation else {
            return Ok(vec![unavailable(
                "reconciliation",
                "Reconciliation unavailable",
                "This company's documents cannot be read with your current access.",
            )?]);
        };
        let can_retry =
            self.allowed(db, scope, SUBMIT).await? && self.allowed(db, scope, POST_ENTRIES).await?;
        let can_settle =
            !reconciliation.unposted.is_empty() && self.allowed(db, scope, crate::SETTINGS).await?;
        let mut parts = Vec::new();
        for (index, rows, kind, title, empty, label, event) in [
            (
                0,
                &reconciliation.unposted,
                "unposted",
                "Valid, with no journal entry",
                "Every valid e-invoice is in the books.",
                "Post again",
                "retry_posting",
            ),
            (
                1,
                &reconciliation.unreversed,
                "unreversed",
                "Cancelled, with a journal entry not reversed",
                "Every cancelled e-invoice has its journal entry reversed.",
                "Reverse again",
                "retry_reversal",
            ),
        ] {
            let rows = rows
                .iter()
                .map(|r| {
                    let id = r.document.id;
                    let mut row =
                        document_row(&r.document, &format!("einvoice-{kind}-{id}"), self.framed)?
                            .slot(
                                "type",
                                Html::text(
                                    &Einvoice::authority()
                                        .document_type_name(&r.document.document_type),
                                ),
                            )
                            .slot(
                                "entry",
                                match r.ledger_entry_id {
                                    Some(id) => render(EntryById { id })?,
                                    None => Html::text("—"),
                                },
                            )
                            .slot(
                                "reason",
                                Html::text(r.reason.as_deref().unwrap_or("not attempted")),
                            );
                    // Retrying acts on this row: an icon button with its name.
                    if can_retry {
                        let tooltip = format!("{label} {}", r.document.code_number);
                        row.actions = render(IconButton {
                            id: &format!("einvoice-{}-{id}", event.replace('_', "-")),
                            event,
                            name: "id",
                            value: &id.to_string(),
                            button_type: "button",
                            title: &tooltip,
                            ..IconButton::new("arrow-path", &tooltip)
                        })?;
                    }
                    Ok(row)
                })
                .collect::<Result<Vec<_>>>()?;
            // A posting refused for its accounts is fixed on the setup page,
            // where they are chosen; this section links there.
            let mut content = Html::EMPTY;
            if index == 0 && can_settle {
                content.push(&render(SettingsNote {
                    href: &format!(
                        "/finance/einvoice/setup#{}",
                        super::posting_accounts::ANCHOR
                    ),
                })?);
            }
            content.push(&self.table(index, rows, title, empty, can_retry)?);
            parts.push(section(
                &format!("einvoice-{kind}"),
                title,
                "",
                true,
                content,
            )?);
        }
        Ok(parts)
    }

    fn setup(&self, display: &DisplayContext, scope: &Scope) -> Result<Vec<Html>> {
        let edit = |id: &str, href: &str| {
            render(Button {
                id,
                href,
                body: Html::text("Edit e-invoice settings"),
                ..Button::default()
            })
        };
        let Some(s) = &self.setup else {
            return Ok(vec![unavailable(
                "setup",
                "Setup unavailable",
                "This company's e-invoice setup cannot be read with your current access.",
            )?]);
        };
        let connection_href = settings_href(scope, &connection_keys(&s.environment));
        let certificate_href = settings_href(scope, CERTIFICATE_KEYS);
        let supplier_href = settings_href(scope, SUPPLIER_KEYS);
        let mut connection = facts(
            "einvoice-connection-facts",
            vec![
                ("Environment", Html::text(&super::sentence(&s.environment))),
                (
                    "Client ID",
                    Html::text(if s.client_id_set { "Set" } else { "Not set" }),
                ),
                (
                    "Client secret",
                    Html::text(if s.client_secret_set {
                        "Set"
                    } else {
                        "Not set"
                    }),
                ),
                (
                    "Client secret expires",
                    Html::text(&bilibi_finance_ledger::dates::display_text(
                        s.client_secret_expires_on
                            .as_deref()
                            .unwrap_or("Not recorded"),
                    )),
                ),
            ],
        )?;
        connection.push(&edit("einvoice-connection-edit", &connection_href)?);
        connection.push(&render(Button {
            id: "einvoice-test-connection",
            event: "test_connection",
            button_type: "button",
            body: Html::text("Test connection"),
            ..Button::default()
        })?);
        let mut parts = vec![section(
            "einvoice-connection",
            "Connection",
            "",
            false,
            connection,
        )?];
        let certificate = match &s.certificate {
            CertificateSetup::Missing => render(
                EmptyState::missing(
                    "No certificate",
                    "Add the company's certificate and private key in the e-invoice settings.",
                )
                .id("einvoice-certificate-missing")
                .action(edit("einvoice-certificate-add", &certificate_href)?),
            )?,
            CertificateSetup::Unreadable => render(
                EmptyState::missing(
                    "Certificate unreadable",
                    "The stored certificate cannot be read as an X.509 certificate. Add it again.",
                )
                .id("einvoice-certificate-invalid")
                .action(edit("einvoice-certificate-replace", &certificate_href)?),
            )?,
            CertificateSetup::Facts(c) => {
                let mut html = facts(
                    "einvoice-certificate-facts",
                    vec![
                        ("Issuer", Html::text(&c.issuer_name)),
                        ("Serial number", Html::text(&c.serial_number)),
                        (
                            "TIN on certificate",
                            Html::text(c.tax_id.as_deref().unwrap_or("—")),
                        ),
                        (
                            "Registration number on certificate",
                            Html::text(c.registration_number.as_deref().unwrap_or("—")),
                        ),
                        (
                            "Valid until",
                            instant("einvoice-certificate-expiry", c.not_after, display)?,
                        ),
                        ("Days left", Html::text(&c.days_until_expiry.to_string())),
                        (
                            "Private key",
                            Html::text(if c.private_key_matches {
                                "Matches the certificate"
                            } else {
                                "Missing or does not match the certificate"
                            }),
                        ),
                        (
                            "Supplier TIN",
                            Html::text(if s.tax_id_matches_certificate {
                                "Matches the certificate"
                            } else {
                                "Differs from the certificate"
                            }),
                        ),
                    ],
                )?;
                html.push(&edit("einvoice-certificate-edit", &certificate_href)?);
                html
            }
        };
        parts.push(section(
            "einvoice-certificate",
            "Signing certificate",
            "",
            false,
            certificate,
        )?);
        if !s.expiring.is_empty() {
            let what = s
                .expiring
                .iter()
                .map(|key| {
                    if *key == "certificate" {
                        "The certificate"
                    } else {
                        "The client secret"
                    }
                })
                .collect::<Vec<_>>()
                .join(" and ");
            let description = format!(
                "{what} expires within {} days or has expired. Submissions fail once it does.",
                s.expiry_alert_days
            );
            parts.push(render(Card {
                id: "einvoice-expiry-alert",
                role: "alert",
                inner_class: "p-5 sm:p-6",
                body: render(SectionHeading {
                    id: "einvoice-expiry-heading",
                    title: "Renew soon",
                    description: &description,
                    ..SectionHeading::default()
                })?,
                ..Card::default()
            })?);
        }
        let supplier = if s.supplier_missing.is_empty() {
            let mut html = render(SupplierComplete {})?;
            html.push(&edit("einvoice-supplier-edit", &supplier_href)?);
            html
        } else {
            let missing = s
                .supplier_missing
                .iter()
                .map(|field| supplier_label(field))
                .collect::<Vec<_>>()
                .join(", ");
            render(
                EmptyState::missing(
                    "Supplier profile incomplete",
                    format!("Set {missing} in the e-invoice settings before issuing documents."),
                )
                .id("einvoice-supplier-incomplete")
                .action(edit("einvoice-supplier-complete", &supplier_href)?),
            )?
        };
        parts.push(section(
            "einvoice-supplier",
            "Supplier profile",
            "",
            false,
            supplier,
        )?);
        parts.push(section(
            super::posting_accounts::ANCHOR,
            "Posting accounts",
            "A valid e-invoice with no invoice or bill behind it is posted to these accounts.",
            false,
            self.posting.facts(&s.posting_accounts)?,
        )?);
        Ok(parts)
    }

    fn table(
        &self,
        index: usize,
        rows: Vec<FlexRow>,
        caption: &str,
        empty: &str,
        actions: bool,
    ) -> Result<Html> {
        let c = &self.columns[index];
        let event = format!("grid_{index}");
        let mut table = FlexTable::new(&c.id, c.flex_columns(), rows)
            .sorted(self.list.sort_by.as_deref(), self.list.sort_dir);
        table.zoom = c.zoom;
        table.suggestions = c.flex_suggestions();
        table.add_query = &c.add_query;
        table.event = &event;
        table.caption = caption;
        table.framed = false;
        table.actions = actions;
        table.empty = Some(TableEmpty::Content(Html::text(empty)));
        render(table)
    }
}

fn company(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .ok_or(Error::Forbidden)
}

fn month(value: Option<&str>) -> Date {
    if let Some(date) = value
        .filter(|v| v.len() == 7)
        .and_then(|v| format!("{v}-01").parse::<Date>().ok())
    {
        return date;
    }
    let now = Timestamp::now();
    let this = now
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .first_of_month();
    if Einvoice::authority().consolidation_window(this).until <= now {
        this
    } else {
        this.yesterday()
            .expect("current month has predecessor")
            .first_of_month()
    }
}

fn issue_number(value: &Value) -> String {
    value["issue[code_number]"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn issue_error(error: &EinvoiceError) -> String {
    match error {
        EinvoiceError::PeriodNotEnded => {
            "The month has not ended yet; its consolidated document is issued after it ends.".into()
        }
        EinvoiceError::ConsolidationWindowClosed => {
            "The time the authority allows for this month's consolidated document has passed."
                .into()
        }
        EinvoiceError::NothingToConsolidate => {
            "No document of this month can be consolidated.".into()
        }
        EinvoiceError::CodeNumberTaken => "That number is already used in this environment.".into(),
        EinvoiceError::Unauthorized => "You do not have permission to issue documents.".into(),
        EinvoiceError::CompanyArchived => "The company is archived.".into(),
        EinvoiceError::NotConsolidatable(id) => {
            format!("Document #{id} can no longer be consolidated; reload the page.")
        }
        EinvoiceError::Invalid(fields) => {
            let mut grouped: Vec<(String, Vec<&str>)> = Vec::new();
            for field in fields {
                if let Some((_, messages)) = grouped.iter_mut().find(|(key, _)| key == &field.field)
                {
                    messages.push(&field.message);
                } else {
                    grouped.push((field.field.clone(), vec![&field.message]));
                }
            }
            let errors = grouped
                .iter()
                .map(|(key, messages)| {
                    let path = key
                        .split(['.', '[', ']'])
                        .filter(|s| !s.is_empty())
                        .map(|s| {
                            s.parse::<usize>()
                                .map_or_else(|_| s.to_owned(), |n| (n + 1).to_string())
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("{path} {}", messages.join(", "))
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("The consolidated document was refused: {errors}.")
        }
        // Do not expose database errors or internal response bodies in a flash.
        _ => "The consolidated document could not be issued.".into(),
    }
}

pub(crate) fn retry_error(error: &EinvoiceError) -> String {
    match error {
        EinvoiceError::LedgerFollowUpFailed(reason) => format!("It failed again: {reason}."),
        EinvoiceError::Unauthorized => "You do not have permission to post to the ledger.".into(),
        EinvoiceError::NotPostable => "Only a valid document can be posted.".into(),
        EinvoiceError::NotReversible => "Only a cancelled document can be reversed.".into(),
        EinvoiceError::CompanyArchived => "The company is archived.".into(),
        EinvoiceError::DocumentNotFound => "The document no longer exists.".into(),
        _ => "Nothing was changed. Reload the page and try again.".into(),
    }
}

fn issue_contract_error(error: bilibi_agent_api::Error) -> Result<String> {
    use bilibi_agent_api::Error as E;
    match error {
        E::Backend(e @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal)) => {
            Err(e)
        }
        E::Forbidden | E::Backend(Error::Forbidden) => {
            Ok(issue_error(&EinvoiceError::Unauthorized))
        }
        E::Backend(Error::Conflict) => {
            Ok("Nothing was changed. Reload the page and try again.".into())
        }
        E::Backend(e) => Err(e),
        E::InvalidInput(fields) => {
            if let Some(base) = fields.get("base").and_then(|v| v.first()) {
                return Ok(base.clone());
            }
            let errors: Vec<crate::FieldError> = fields
                .into_iter()
                .flat_map(|(field, msgs)| {
                    msgs.into_iter()
                        .map(move |msg| crate::FieldError::new(field.clone(), msg))
                })
                .collect();
            Ok(issue_error(&EinvoiceError::Invalid(errors)))
        }
        _ => Ok(issue_error(&EinvoiceError::InvalidOption)),
    }
}

fn retry_contract_error(error: bilibi_agent_api::Error) -> Result<String> {
    use bilibi_agent_api::Error as E;
    match error {
        E::Backend(e @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal)) => {
            Err(e)
        }
        E::Forbidden | E::Backend(Error::Forbidden) => {
            Ok(retry_error(&EinvoiceError::Unauthorized))
        }
        E::NotFound => Ok(retry_error(&EinvoiceError::DocumentNotFound)),
        E::Backend(Error::Conflict) => {
            Ok("Nothing was changed. Reload the page and try again.".into())
        }
        E::Backend(e) => Err(e),
        E::InvalidInput(fields) => Ok(fields
            .get("base")
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_else(|| retry_error(&EinvoiceError::InvalidOption))),
        _ => Ok(retry_error(&EinvoiceError::InvalidOption)),
    }
}

fn connection_error(error: &EinvoiceError) -> &'static str {
    match error {
        EinvoiceError::MissingCredentials => {
            "Connection not tested: set the client ID and client secret for this environment first."
        }
        EinvoiceError::Unauthorized => {
            "Connection not tested: you do not have permission to manage e-invoice settings."
        }
        _ => "The connection test failed.",
    }
}

fn connection_outcome(outcome: LoginOutcome) -> String {
    match outcome {
        LoginOutcome::MissingCredentials => {
            connection_error(&EinvoiceError::MissingCredentials).into()
        }
        LoginOutcome::Refused(status) => {
            // The HTTP status is for the log, never for a person.
            let _ = status;
            "MyInvois did not accept the client ID and secret. Check both in e-invoice setup."
                .into()
        }
        LoginOutcome::RateLimited { seconds, .. } => {
            format!("The authority is limiting logins. Try again in {seconds} seconds.")
        }
        LoginOutcome::Unreachable => "The authority could not be reached. Try again later.".into(),
        _ => "The connection test failed.".into(),
    }
}

fn supplier_label(field: &str) -> &str {
    match field {
        "tax_id" => "supplier TIN",
        "registration_number" => "registration number",
        "industry_code" => "industry classification code",
        "business_activity" => "business activity",
        "address_line1" => "address line 1",
        "state_code" => "state code",
        "country_code" => "country code",
        other => other,
    }
}

fn document_row(d: &DocumentSummary, row_id: &str, framed: bool) -> Result<FlexRow> {
    let mut row = FlexRow::new(d.id.to_string());
    row.dom_id = Some(row_id.into());
    let kind = match d.status.as_str() {
        "valid" => BadgeKind::Success,
        "submitted" | "consolidated" | "issued" | "released" => BadgeKind::Plain,
        "cancelled" | "rejected" => BadgeKind::Warning,
        _ => BadgeKind::Danger,
    };
    Ok(row
        .slot(
            "number",
            render(RecordLink {
                workspace: framed,
                kind: "finance/einvoice",
                record_id: &d.id.to_string(),
                href: &format!("/finance/einvoice/documents/{}", d.id),
                body: Html::text(&d.code_number),
                class: "font-medium text-ink-strong hover:underline",
            })?,
        )
        .slot(
            "status",
            render(Badge::status(kind, crate::fiscal::status_label(&d.status)))?,
        )
        .slot(
            "payable",
            Html::text(&crate::currency::display_payable(
                d.payable_amount,
                &d.currency_code,
                d.exchange_rate,
            )),
        ))
}

fn facts(id: &str, items: Vec<(&str, Html)>) -> Result<Html> {
    render(Facts {
        id,
        items: items
            .into_iter()
            .map(|(title, value)| Fact {
                title,
                value,
                ..Fact::default()
            })
            .collect(),
    })
}

fn section(id: &str, title: &str, description: &str, flat: bool, content: Html) -> Result<Html> {
    let heading = format!("{id}-heading");
    let mut body = render(SectionHeading {
        id: &heading,
        title,
        description,
        class: if flat { "p-5 pb-0" } else { "" },
        ..SectionHeading::default()
    })?;
    body.push(&content);
    render(Card {
        id,
        role: "region",
        labelledby: &heading,
        inner_class: if flat { "p-0" } else { "p-5 sm:p-6" },
        body,
        ..Card::default()
    })
}

fn unavailable(operation: &str, title: &str, reason: &str) -> Result<Html> {
    render(EmptyState::missing(title, reason).id(format!("einvoice-{operation}-unavailable")))
}

fn instant(id: &str, at: Timestamp, display: &DisplayContext) -> Result<Html> {
    let value = display.render(at, Format::DateTime, Precision::Minute);
    render(Instant {
        instant_id: id,
        value: bilibi_ui::flex_table::Instant::new(
            &value.iso,
            &value.text,
            &value.company,
            &value.utc,
            value.mode.as_str(),
        ),
    })
}

fn render(fragment: impl Template) -> Result<Html> {
    Html::render(&fragment).map_err(|_| Error::Internal)
}

const CERTIFICATE_KEYS: &str = "finance.einvoice.certificate_pem,finance.einvoice.private_key_pem,finance.einvoice.expiry_alert_days";
const SUPPLIER_KEYS: &str = "finance.einvoice.supplier.";

fn connection_keys(environment: &str) -> String {
    let environment = if environment == "production" {
        "production"
    } else {
        "sandbox"
    };
    format!(
        "finance.einvoice.environment,finance.einvoice.{environment}.client_id,finance.einvoice.{environment}.client_secret,finance.einvoice.{environment}.secret_expires_on"
    )
}

/// This company's e-invoice settings in System settings, limited to `keys`.
/// A token ending in `.` is a prefix. Commas are encoded so the list keeps them.
fn settings_href(scope: &Scope, keys: &str) -> String {
    let mut href = match scope.current_company() {
        Some(id) => format!(
            "/system/settings?company={}&module=finance/einvoice",
            id.get()
        ),
        None => "/system/settings?module=finance/einvoice".into(),
    };
    if !keys.is_empty() {
        href.push_str("&keys=");
        for byte in keys.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    href.push(byte as char)
                }
                _ => href.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    href
}

/// A ledger entry, linked to its journal.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="text-link hover:underline">Open journal</a>"#,
    ext = "html"
)]
struct EntryById {
    id: i64,
}

/// Where the posting accounts are chosen, above the documents they hold back.
#[derive(Template)]
#[template(
    source = r#"<p id="einvoice-unposted-settings" class="px-5 pb-3 text-sm text-ink-muted"><a href="{{ href }}" class="text-action underline">Choose the accounts</a>, then post these again.</p>"#,
    ext = "html"
)]
struct SettingsNote<'a> {
    href: &'a str,
}

#[derive(Template)]
#[template(path = "page.html")]
struct PageView<'a> {
    page_id: &'a str,
    variant: PageVariant,
    flash: FlashMap<'a>,
    parts: Vec<Html>,
}
#[derive(Template)]
#[template(path = "consolidation_forms.html")]
struct ConsolidationForm {
    issue: bool,
    month_control_revision: u64,
    field: Field,
}
#[derive(Template)]
#[template(path = "instant.html")]
struct Instant<'a> {
    instant_id: &'a str,
    value: bilibi_ui::flex_table::Instant,
}
#[derive(Template)]
#[template(path = "supplier_complete.html")]
struct SupplierComplete {}
#[derive(Template)]
#[template(
    source = r#"<span id="{{ deadline_id }}">{{ text }}</span>"#,
    ext = "html"
)]
struct Deadline<'a> {
    deadline_id: &'a str,
    text: &'a str,
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "consolidation" => Some("E-invoice consolidation"),
            "reconciliation" => Some("E-invoices not in the books"),
            "setup" => Some("E-invoice settings"),
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let mut state = State::new(self.clone(), &request)?;
            state.load(request.db, scope).await?;
            Ok(PageBody {
                html: state.render(request.db, scope).await?,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let mut state = State::new(self.clone(), &request)?;
            state
                .load(request.db, request.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(Some(Box::new(state) as Box<dyn LiveState<Scope, Error>>))
        })
    }
}

impl LiveState<Scope, Error> for State {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Event(value) => {
                    self.event(request.db, request.scope, request.credential, value)
                        .await?
                }
                LiveInput::Params(query) => {
                    let next = month(query.get("month").map(String::as_str));
                    if next != self.month {
                        // The pinned patcher preserves a focused input's dirty value.
                        // Replace only this control on Back/Forward, not while editing.
                        self.month_control_revision += 1;
                    }
                    self.month = next;
                    self.load(request.db, request.scope).await?;
                }
                LiveInput::Refresh => self.load(request.db, request.scope).await?,
            }
            let mut query = HashMap::new();
            if self.operation == "consolidation" {
                query.insert("month".into(), self.month.strftime("%Y-%m").to_string());
            }
            let redirect = self.redirect.take();
            let flash = if redirect.is_some() {
                self.flash.take()
            } else {
                None
            };
            Ok(LiveBody {
                html: self.render(request.db, request.scope).await?,
                query,
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }
}
