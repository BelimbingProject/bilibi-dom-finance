//! Bilimbi `Web.DocumentsLive`: URL-backed filters and paging, fixed newest-first order.
use super::new_document::{NewDocument, Outcome, EVENT};
use super::*;
use crate::{DocumentPage, DocumentQuery};
use bilibi_agent_api::page::Call;
use bilibi_finance_ledger::FiscalStart;
use bilibi_ui::{
    params, Alert, BuiltinColumn, Button, Choice, CreateButton, EmptyState, Filter, FilterToolbar,
    FlashMap, IconButton, ListSpec, ListState, PageCounts, Pagination, RecordLink, StatusKind,
    TableEmpty, ToolbarControl, NO_FLASH,
};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        filters: [
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "",
                        "issued",
                        "submitted",
                        "refused",
                        "valid",
                        "invalid",
                        "cancelled",
                        "rejected",
                        "consolidated",
                        "released",
                    ],
                    "",
                ),
            ),
            (
                "document_type".into(),
                Filter::one_of(&["", "01", "02", "03", "04", "11", "12", "13", "14"], ""),
            ),
            (
                "environment".into(),
                Filter::one_of(&["", "sandbox", "production"], ""),
            ),
            (
                "attention".into(),
                Filter::one_of(&["", "needs_action", "not_in_books"], ""),
            ),
        ]
        .into(),
        ..ListSpec::default()
    }
    .shared()
    .expect("e-invoice list spec")
});

pub(super) struct Index {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    documents: Option<DocumentPage>,
    reconciliation: Option<crate::Reconciliation>,
    framed: bool,
    /// The document an address asked to start an e-invoice for
    /// (`FiscalStart`), opened once.
    requested: Option<(String, String)>,
    /// The New e-invoice dialog, while it is open.
    new: Option<NewDocument>,
    /// Number of pending cash-discount settlement notes ready to stage.
    pending_settlement_notes: usize,
    next_year: Option<bilibi_finance_ledger::NextYearNotice>,
    flash: Option<(StatusKind, String)>,
}
#[derive(Template)]
#[template(path = "documents.html")]
struct View<'a> {
    title_actions: Html,
    actions: Html,
    next_year_banner: Html,
    toolbar: Html,
    settlement_banner: Html,
    table: Html,
    unavailable: bool,
    dialog: Html,
    flash: FlashMap<'a>,
}

/// The header's button to monthly consolidation.
#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::button(id="einvoice-documents-consolidation", href="/finance/einvoice/consolidation") %}Consolidation{% endcall %}"#,
    ext = "html"
)]
struct HeaderLinks;

impl Index {
    pub fn new(pages: &Pages, query: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let columns = [
            ("code_number", "Number"),
            ("document_type", "Type"),
            ("issued_at", "Issued"),
            ("buyer", "Buyer"),
            ("payable_amount", "Total"),
            ("status", "Status"),
        ]
        .into_iter()
        .map(|(key, name)| {
            let c = BuiltinColumn::new(key, name);
            if key == "payable_amount" {
                c.right()
            } else {
                c
            }
        })
        .collect();
        Ok(Self {
            pages: pages.clone(),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            // The environment is available in the picker even when all rows
            // share one. Distinguish test numbers on a mixed page below.
            columns: ListColumns::mount("einvoice-documents", columns)
                .map_err(|_| Error::Internal)?
                .with_record_fields([
                    bilibi_ui::RecordField::new(
                        "environment",
                        "Environment",
                        bilibi_ui::RecordFieldType::String,
                    ),
                    bilibi_ui::RecordField::new(
                        "currency_code",
                        "Currency",
                        bilibi_ui::RecordFieldType::String,
                    ),
                    bilibi_ui::RecordField::new(
                        "exchange_rate",
                        "Exchange rate",
                        bilibi_ui::RecordFieldType::String,
                    ),
                    bilibi_ui::RecordField::new(
                        "myr_equivalent",
                        "MYR equivalent",
                        bilibi_ui::RecordFieldType::String,
                    ),
                ]),
            documents: None,
            reconciliation: None,
            framed,
            requested: FiscalStart::read(query),
            new: None,
            pending_settlement_notes: 0,
            next_year: None,
            flash: None,
        })
    }
    /// Opens the New e-invoice dialog for the document the address names.
    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some((module, record)) = self.requested.take() {
            self.new = Some(NewDocument::start(db, &self.pages, scope, &module, &record).await?);
        }
        Ok(())
    }
    /// Recording it against the invoice's journal entry and sending it take
    /// all three grants.
    async fn can_start(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<bool> {
        Ok(self.pages.allowed(db, scope, crate::ISSUE).await?
            && self.pages.allowed(db, scope, crate::SUBMIT).await?
            && self
                .pages
                .allowed(db, scope, bilibi_finance_ledger::VIEW)
                .await?)
    }
    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        let query = DocumentQuery {
            search: self.list.search.clone(),
            status: self.list.filters["status"].clone(),
            document_type: self.list.filters["document_type"].clone(),
            environment: self.list.filters["environment"].clone(),
            needs_action: self.list.filters["attention"] == "needs_action",
            not_in_books: self.list.filters["attention"] == "not_in_books",
            page: self.list.page,
            page_size: self.list.page_size,
        };
        let company_id = company(scope)?;
        self.documents = match self
            .pages
            .einvoice
            .list_documents(db, scope, company_id, &query)
            .await
        {
            Ok(page) => {
                self.list.clamp_to_last_page(page.total_pages, true);
                Some(page)
            }
            Err(EinvoiceError::Failed(error)) => return Err(error),
            Err(_) => None,
        };
        self.reconciliation = if self.documents.is_some() {
            self.pages
                .einvoice
                .reconciliation(db, scope, company_id)
                .await
                .ok()
        } else {
            None
        };
        self.pending_settlement_notes =
            if self.documents.is_some() && self.pages.allowed(db, scope, crate::ISSUE).await? {
                self.pages
                    .read(
                        db,
                        scope,
                        "finance.einvoice.settlement_note.list",
                        json!({"pending_only": true}),
                    )
                    .await
                    .ok()
                    .and_then(|v| v["records"].as_array().cloned())
                    .map(|rows| {
                        rows.iter()
                            .filter(|row| row["ready"] == json!(true))
                            .count()
                    })
                    .unwrap_or(0)
            } else {
                0
            };
        self.next_year =
            bilibi_finance_ledger::read_next_year_notice(&self.pages.contracts, db, scope, false)
                .await;
        self.columns.load(
            self.documents
                .as_ref()
                .map_or(&[], |p| p.entries.as_slice()),
            |d| d.id.to_string(),
        );
        Ok(())
    }
    async fn body(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let display = self.pages.display(db, scope).await?;
        let mut statuses = vec![Choice::new("All statuses", "")];
        statuses.extend(crate::documents::STATUS_EVENTS.iter().map(|s| {
            Choice::new(
                match *s {
                    "released" => "Released",
                    s => crate::fiscal::status_label(s),
                },
                *s,
            )
        }));
        let mut types = vec![Choice::new("All types", "")];
        types.extend(
            crate::Einvoice::authority()
                .issuable_document_types()
                .iter()
                .map(|s| Choice::new(type_label(s), *s)),
        );
        let mut toolbar = FilterToolbar::new(
            "einvoice-documents-filters",
            vec![
                ToolbarControl::search(
                    "einvoice-documents-search",
                    "search",
                    "Search documents",
                    &self.list.search,
                    "Search by number or buyer…",
                ),
                ToolbarControl::select(
                    "einvoice-documents-status",
                    "status",
                    "Filter by status",
                    &self.list.filters["status"],
                    statuses,
                ),
                ToolbarControl::select(
                    "einvoice-documents-type",
                    "document_type",
                    "Filter by type",
                    &self.list.filters["document_type"],
                    types,
                ),
                ToolbarControl::select(
                    "einvoice-documents-environment",
                    "environment",
                    "Filter by environment",
                    &self.list.filters["environment"],
                    vec![
                        Choice::new("All environments", ""),
                        Choice::new("Sandbox", "sandbox"),
                        Choice::new("Production", "production"),
                    ],
                ),
                ToolbarControl::select(
                    "einvoice-documents-attention",
                    "attention",
                    "Filter by what needs action",
                    &self.list.filters["attention"],
                    vec![
                        Choice::new("All documents", ""),
                        Choice::new("Still to act on", "needs_action"),
                        Choice::new("Not in the books", "not_in_books"),
                    ],
                ),
            ],
        );
        toolbar.event = "filter";
        let can_retry = self.pages.allowed(db, scope, crate::SUBMIT).await?
            && self
                .pages
                .allowed(db, scope, bilibi_finance_ledger::POST_ENTRIES)
                .await?;
        let unposted: HashSet<i64> = self
            .reconciliation
            .as_ref()
            .into_iter()
            .flat_map(|r| r.unposted.iter().map(|row| row.document.id))
            .collect();
        let unreversed: HashSet<i64> = self
            .reconciliation
            .as_ref()
            .into_iter()
            .flat_map(|r| r.unreversed.iter().map(|row| row.document.id))
            .collect();
        let mut has_actions = false;
        let mut rows = Vec::new();
        if let Some(page) = &self.documents {
            let mixed = page.entries.iter().any(|d| d.environment == "production")
                && page.entries.iter().any(|d| d.environment == "sandbox");
            for d in &page.entries {
                let number = if mixed && d.environment == "sandbox" {
                    format!("{} · Sandbox", d.code_number)
                } else {
                    d.code_number.clone()
                };
                let key = d.id.to_string();
                let address = format!("{ADDRESS}/{}", d.id);
                let mut row = FlexRow::new(&key);
                row.dom_id = Some(format!("einvoice-document-{}", d.id));
                if can_retry {
                    if unposted.contains(&d.id) {
                        let tooltip = format!("Post again {}", d.code_number);
                        row.actions = render(IconButton {
                            id: &format!("einvoice-retry-posting-{}", d.id),
                            event: "retry_posting",
                            name: "id",
                            value: &key,
                            button_type: "button",
                            title: &tooltip,
                            ..IconButton::new("arrow-path", &tooltip)
                        })?;
                        has_actions = true;
                    } else if unreversed.contains(&d.id) {
                        let tooltip = format!("Reverse entry for {}", d.code_number);
                        row.actions = render(IconButton {
                            id: &format!("einvoice-retry-reversal-{}", d.id),
                            event: "retry_reversal",
                            name: "id",
                            value: &key,
                            button_type: "button",
                            title: &tooltip,
                            ..IconButton::new("arrow-uturn-left", &tooltip)
                        })?;
                        has_actions = true;
                    }
                }
                rows.push(
                    row.slot(
                        "code_number",
                        render(RecordLink {
                            workspace: self.framed,
                            kind: "finance/einvoice",
                            record_id: &key,
                            href: &address,
                            body: Html::text(&number),
                            class: "font-medium text-ink-strong hover:underline",
                        })?,
                    )
                    .slot(
                        "document_type",
                        render(Badge {
                            kind: BadgeKind::Neutral,
                            dot: false,
                            class: "",
                            body: Html::text(&type_label(&d.document_type)),
                        })?,
                    )
                    .cell(
                        "issued_at",
                        time_cell(&display, d.issued_at, Precision::Minute),
                    )
                    .cell(
                        "buyer",
                        Cell::text(d.counterparty_name.as_deref().unwrap_or("")),
                    )
                    .cell(
                        "payable_amount",
                        Cell::text(crate::currency::display_payable(
                            d.payable_amount,
                            &d.currency_code,
                            d.exchange_rate,
                        )),
                    )
                    .slot("status", status_badge(&d.status)?)
                    .cell("environment", Cell::text(sentence(&d.environment)))
                    .cell("currency_code", Cell::text(&d.currency_code))
                    .cell(
                        "exchange_rate",
                        Cell::text(
                            crate::currency::format_rate(&d.currency_code, d.exchange_rate)
                                .unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .cell(
                        "myr_equivalent",
                        Cell::text(
                            crate::currency::foreign_rate(&d.currency_code, d.exchange_rate)
                                .and_then(|rate| {
                                    crate::currency::convert(
                                        d.payable_amount,
                                        rate,
                                        crate::myinvois::TAX_PLACES,
                                    )
                                })
                                .map_or_else(
                                    || "—".into(),
                                    |amount| {
                                        format!(
                                            "{} {}",
                                            crate::currency::shown(amount),
                                            crate::Einvoice::authority().tax_currency()
                                        )
                                    },
                                ),
                        ),
                    ),
                );
            }
        }
        let mut grid = FlexTable::new(
            "einvoice-documents-table",
            self.columns.flex_columns(),
            rows,
        );
        grid.event = "grid";
        grid.framed = false;
        grid.actions = has_actions;
        grid.caption = "E-invoices";
        grid.zoom = self.columns.zoom;
        grid.suggestions = self.columns.flex_suggestions();
        grid.empty = Some(TableEmpty::Content(Html::text(
            "No documents match the current filters.",
        )));
        if let Some(page) = &self.documents {
            let mut p = Pagination::new(
                "einvoice-documents-pagination",
                PageCounts::new(self.list.page, self.list.page_size, page.total_entries),
                &[25, 50, 100, 300],
            );
            p.filters_event = "filter";
            grid = grid.pagination(p);
        }
        let mut actions = render(HeaderLinks)?;
        if self.documents.is_some() && self.can_start(db, scope).await? {
            actions.push(&render(CreateButton {
                noun: "E-invoice",
                id: "einvoice-documents-new",
                event: "new_einvoice",
                ..CreateButton::default()
            })?);
        }
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Info => flash.info = message,
                _ => flash.error = message,
            }
        }
        let settlement_banner = if self.pending_settlement_notes > 0 {
            let n = self.pending_settlement_notes;
            let words = if n == 1 {
                "1 cash-discount e-invoice note is ready to stage.".to_owned()
            } else {
                format!("{n} cash-discount e-invoice notes are ready to stage.")
            };
            let mut body = Html::text(&words);
            body.push(&Html::text(" "));
            body.push(&render(Button {
                id: "einvoice-stage-settlement-notes",
                event: "stage_settlement_notes",
                button_type: "button",
                working: "Staging…",
                body: Html::text("Stage cash-discount notes"),
                ..Button::default()
            })?);
            render(Alert {
                id: "einvoice-pending-settlement-notes",
                kind: StatusKind::Info,
                class: "mt-4",
                body,
            })?
        } else {
            Html::EMPTY
        };
        let next_year_banner = match &self.next_year {
            Some(notice) => notice.render("einvoice-documents-next-year", None)?,
            None => Html::EMPTY,
        };
        View {
            dialog: match &self.new {
                Some(dialog) => dialog.dialog()?,
                None => Html::EMPTY,
            },
            title_actions: bilibi_ui::Html::EMPTY,
            actions,
            next_year_banner,
            toolbar: render(toolbar)?,
            settlement_banner,
            table: render(grid)?,
            unavailable: self.documents.is_none(),
            flash,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Index {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut opened = None;
            let mut back = None;
            let mut notice = None;
            let reload = match request.input {
                LiveInput::Refresh => true,
                LiveInput::Params(values) => {
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                    if self.new.is_none() {
                        self.requested = FiscalStart::read(values);
                        self.open_requested(request.db, request.scope).await?;
                    }
                    true
                }
                LiveInput::Event(value) => {
                    match value.get("type").and_then(serde_json::Value::as_str) {
                        Some("clear-flash") => {
                            messages::clear_flash(&mut self.flash, value);
                            false
                        }
                        Some(bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT) => {
                            let outcome = bilibi_finance_ledger::open_next_year(
                                &self.pages.contracts,
                                request.db,
                                request.scope,
                                request.credential,
                                PAGES,
                                value,
                            )
                            .await?;
                            self.flash = Some(outcome.clone());
                            notice = Some(outcome);
                            true
                        }
                        Some(event @ ("retry_posting" | "retry_reversal")) => {
                            let id = params::positive_id(value["id"].as_str()).unwrap_or(0);
                            self.flash = Some(
                                super::retry::run_retry(
                                    &self.pages,
                                    request.db,
                                    request.scope,
                                    request.credential,
                                    event,
                                    id,
                                )
                                .await?,
                            );
                            notice = self.flash.clone();
                            true
                        }
                        Some("stage_settlement_notes") => {
                            let call = Call {
                                scope: request.scope,
                                credential: request.credential,
                                service: PAGES,
                                event: "stage_settlement_notes",
                                contract: "finance.einvoice.settlement_note.stage",
                            };
                            match self
                                .pages
                                .contracts
                                .submit(
                                    request.db,
                                    &call,
                                    json!({"company_id": company(request.scope)?}),
                                )
                                .await
                            {
                                Ok(answer) => {
                                    let created = answer["result"]["record"]["staged"]
                                        .as_array()
                                        .map(|rows| {
                                            rows.iter()
                                                .filter(|r| r["created"] == json!(true))
                                                .count()
                                        })
                                        .unwrap_or(0);
                                    self.flash = Some(if created == 1 {
                                        (
                                            StatusKind::Success,
                                            "Staged 1 cash-discount e-invoice note.".into(),
                                        )
                                    } else if created > 1 {
                                        (
                                            StatusKind::Success,
                                            format!(
                                                "Staged {created} cash-discount e-invoice notes."
                                            ),
                                        )
                                    } else {
                                        (
                                            StatusKind::Info,
                                            "All eligible cash-discount e-invoice notes are already staged."
                                                .into(),
                                        )
                                    });
                                }
                                Err(bilibi_agent_api::Error::Forbidden) => {
                                    self.flash =
                                        Some((StatusKind::Error, bilibi_ui::forbidden("do that")));
                                }
                                Err(bilibi_agent_api::Error::Backend(err)) => return Err(err),
                                Err(_) => {
                                    self.flash = Some((
                                        StatusKind::Error,
                                        "Nothing was changed. Reload the page and try again."
                                            .into(),
                                    ));
                                }
                            }
                            notice = self.flash.clone();
                            true
                        }
                        Some("new_einvoice") => {
                            self.new = if self.can_start(request.db, request.scope).await? {
                                Some(
                                    NewDocument::choose(request.db, &self.pages, request.scope)
                                        .await?,
                                )
                            } else {
                                None
                            };
                            false
                        }
                        Some("einvoice_change" | "cancel_einvoice" | EVENT) => {
                            let Some(dialog) = &mut self.new else {
                                return Err(Error::Invalid);
                            };
                            match dialog
                                .event(
                                    request.db,
                                    &self.pages,
                                    request.scope,
                                    request.credential,
                                    value,
                                )
                                .await?
                            {
                                Outcome::Stay => {
                                    if value["type"] == EVENT {
                                        notice = dialog.error_notice();
                                    }
                                    false
                                }
                                Outcome::Close => {
                                    self.new = None;
                                    false
                                }
                                Outcome::Back(href) => {
                                    self.new = None;
                                    back = Some(href);
                                    false
                                }
                                Outcome::Opened(href, flash) => {
                                    self.new = None;
                                    opened = Some((href, flash));
                                    false
                                }
                            }
                        }
                        Some("filter") => {
                            self.list.apply_filters(
                                &params::form_values_checked(value, "filters", params::FIELD_LIMIT)
                                    .map_err(bilibi_database::Error::refused)?,
                            );
                            true
                        }
                        Some("page") => {
                            let p = params::string_values_checked(value, params::FIELD_LIMIT)
                                .map_err(bilibi_database::Error::refused)?;
                            self.list.put_page(p.get("page").map(String::as_str));
                            true
                        }
                        Some("grid") => {
                            self.columns.handle(
                                &params::string_values_checked(value, params::FIELD_LIMIT)
                                    .map_err(bilibi_database::Error::refused)?,
                            );
                            false
                        }
                        _ => return Err(Error::Invalid),
                    }
                }
            };
            if reload {
                self.load(request.db, request.scope).await?;
            }
            if let Some(href) = back {
                return Ok(LiveBody {
                    html: self.body(request.db, request.scope).await?,
                    redirect: Some(href),
                    ..Default::default()
                });
            }
            if let Some((href, flash)) = opened {
                return Ok(LiveBody {
                    html: self.body(request.db, request.scope).await?,
                    redirect: Some(href),
                    flash: Some(flash),
                    ..Default::default()
                });
            }
            Ok(LiveBody {
                html: self.body(request.db, request.scope).await?,
                query: self.list.to_params(),
                notice,
                ..Default::default()
            })
        })
    }
}
