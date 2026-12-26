//! One payment batch run (`/finance/payables/payment-batches/{id}`): the
//! grouped supplier payments, the exported payment file stored in Base
//! Artifacts, bank confirmation import, "Rejected by the bank" on one payment
//! and its undo, and cancellation.
mod dialogs;

use super::{company, format as f, render, Pages};
use crate::{PaymentBatch, POST_PAYMENTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    dates, Account, AccountName, DocumentLayout, MinorUnits, RecordAction, RecordActions, RECORD_DO,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, BackLink, BuiltinColumn, Button, ButtonVariant, Cell, EmptyState, Facts,
    FlashMap, FlexRow, FlexTable, Html, IconButton, ListColumns, RecordField, RecordFieldType,
    StatusKind, Uploads, NO_FLASH,
};
use dialogs::{BatchDialogs, DialogOutcome};
use serde_json::{json, Value};
use std::collections::HashMap;

const BATCHES_HREF: &str = "/finance/payables/payments?tab=batches";

pub(super) struct BatchPage {
    pages: Pages,
    id: i64,
    batch: Option<PaymentBatch>,
    accounts: Vec<Account>,
    units: Option<MinorUnits>,
    batch_units: Option<MinorUnits>,
    book_currency: String,
    can_batch: bool,
    dialogs: BatchDialogs,
    flash: Option<(StatusKind, String)>,
    /// The dialog an address asked for (`?do=`), and the payment it is about.
    requested: Option<(String, Option<i64>)>,
    items: ListColumns,
}

impl BatchPage {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let columns = [
            ("line", "#"),
            ("payment", "Payment"),
            ("party", "Supplier"),
            ("reference", "Reference"),
            ("amount", "Amount"),
            ("status", "Status"),
            ("bank_reference", "Bank response"),
        ]
        .into_iter()
        .map(|(id, label)| {
            let c = BuiltinColumn::new(id, label);
            if id == "amount" {
                c.right()
            } else {
                c
            }
        })
        .collect();
        Ok(Self {
            pages,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            batch: None,
            accounts: Vec::new(),
            units: None,
            batch_units: None,
            book_currency: String::new(),
            can_batch: false,
            dialogs: BatchDialogs::new(),
            flash: None,
            requested: requested(query),
            items: ListColumns::mount("payables-batch-items-table", columns)
                .map_err(|_| Error::Internal)?
                .with_record_fields([RecordField::new(
                    "party_code",
                    "Supplier code",
                    RecordFieldType::String,
                )]),
        })
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.can_batch = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        self.batch = None;
        let Some(company) = company(scope) else {
            return Ok(());
        };
        let answer = self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.payables.payment_batch.get",
                &json!({"company_id": company, "batch_id": self.id}),
            )
            .await;
        if let Ok(answer) = answer {
            self.batch = serde_json::from_value(answer["result"]["record"].clone()).ok();
        }
        let Some(batch) = &self.batch else {
            return Ok(());
        };
        let book = self.pages.book_currency(db, scope).await;
        self.units = book.as_ref().map(|b| b.minor_units);
        self.book_currency = book.as_ref().map(|b| b.code.clone()).unwrap_or_default();
        let units_map = self.pages.units_map(db, scope, book.as_ref()).await;
        self.batch_units = super::fx::minor_units_for(&units_map, self.units, &batch.currency_code);
        self.accounts = self
            .pages
            .ledger
            .list_accounts(db, scope, company)
            .await
            .unwrap_or_default();
        self.items
            .load(&batch.items, |item| item.line_number.to_string());
        Ok(())
    }

    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let Some((action, payment_id)) = self.requested.take() else {
            return Ok(());
        };
        let event = match action.as_str() {
            "export" => "open_export",
            "confirm" => "open_confirm",
            "cancel" => "open_cancel",
            "reject" if payment_id.is_some() => "open_reject",
            "undo_reject" if payment_id.is_some() => "open_undo_reject",
            _ => return Ok(()),
        };
        if self.batch.is_some() {
            let payment_id = payment_id.map(|id| id.to_string());
            self.event(
                db,
                scope,
                "",
                &json!({"type": event, "payment_id": payment_id}),
            )
            .await?;
        }
        Ok(())
    }

    pub(super) fn title(&self) -> Option<String> {
        self.batch
            .as_ref()
            .map(|b| format!("Payment batch #{}", b.batch_number))
    }

    pub(super) async fn body(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Warning => flash.warning = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Info => flash.info = message,
            }
        }
        let Some(b) = &self.batch else {
            let mut missing = EmptyState::missing(
                "Payment batch not found",
                "There is no such payment batch for this company, or it cannot be read with your current access.",
            );
            missing.id = "payables-batch-missing".into();
            missing.action = render(BackLink {
                href: BATCHES_HREF,
                id: "payables-batch-back",
                title: "Back to payment batches",
                ..BackLink::default()
            })?;
            return Missing {
                flash,
                missing: render(missing)?,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                [
                    Some(b.created_by_user_id),
                    b.created_by_impersonator_id,
                    b.exported_by_user_id,
                    b.exported_by_impersonator_id,
                    b.confirmed_by_user_id,
                    b.confirmed_by_impersonator_id,
                    b.cancelled_by_user_id,
                    b.cancelled_by_impersonator_id,
                ]
                .into_iter()
                .chain(
                    b.items
                        .iter()
                        .flat_map(|i| [i.rejected_by_user_id, i.rejected_by_impersonator_id]),
                ),
            )
            .await?;
        let account = self
            .accounts
            .iter()
            .find(|a| a.id == b.paid_from_account_id)
            .map_or_else(
                || "Account unavailable".into(),
                |a| format!("{} · {}", a.name, a.code),
            );
        let batch_units = self.batch_units.or(self.units);
        let total = super::fx::format_amount_pair(
            b.total_amount,
            batch_units,
            &b.currency_code,
            b.functional_total_amount,
            self.units,
            &self.book_currency,
            true,
        );
        let details = render(Facts {
            id: "payables-batch-facts",
            items: vec![
                f::fact("Payment date", &dates::display(b.payment_date)),
                bilibi_ui::Fact {
                    title: "Paid from",
                    value: AccountName::label(&account)?,
                    ..bilibi_ui::Fact::default()
                },
                f::fact("File format", &b.format_display_name),
                f::fact("Payments", &b.item_count.to_string()),
                f::fact("Total amount", &total),
                f::fact("Reference", f::optional(&b.reference)),
                f::fact("Description", f::optional(&b.description)),
            ],
        })?;

        let mut summary = vec![
            bilibi_ui::Fact {
                title: "Status",
                value: f::batch_status(&b.status, b.accepted_count, b.rejected_count)?,
                ..bilibi_ui::Fact::default()
            },
            bilibi_ui::Fact {
                title: "Created",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(b.created_by_user_id),
                    b.created_by_impersonator_id,
                    Some(&b.created_at),
                    "payables-batch-created-at",
                    " · ",
                )?,
                ..bilibi_ui::Fact::default()
            },
        ];
        if let (Some(user), Some(at)) = (b.exported_by_user_id, b.exported_at.as_deref()) {
            summary.push(bilibi_ui::Fact {
                title: "Exported",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(user),
                    b.exported_by_impersonator_id,
                    Some(at),
                    "payables-batch-exported-at",
                    " · ",
                )?,
                ..bilibi_ui::Fact::default()
            });
        }
        let affected_export = b.export_file_name.is_some()
            && b.items.iter().any(|item| item.export_blocker().is_some());
        if let Some(name) = &b.export_file_name {
            summary.push(bilibi_ui::Fact {
                title: if affected_export {
                    "Original file for reconciliation"
                } else {
                    "Payment file"
                },
                value: if b.export_artifact_id.is_some() {
                    render(DownloadLink {
                        id: "payables-batch-export-download",
                        href: format!("/finance/payables/payment-batches/{}/export", b.id),
                        name: name.clone(),
                    })?
                } else {
                    Html::text(name)
                },
                ..bilibi_ui::Fact::default()
            });
        }
        if b.accepted_count.is_some() {
            let acc = b.accepted_count.unwrap_or(0);
            let rej = b.rejected_count.unwrap_or(0);
            let pending = b.item_count - acc - rej;
            let outcome = if pending > 0 {
                format!("{acc} accepted, {rej} rejected, {pending} pending")
            } else {
                format!("{acc} accepted, {rej} rejected")
            };
            summary.push(f::fact("Outcome", &outcome));
        }
        let confirmed = match (&b.confirmation, b.confirmed_at.as_deref()) {
            (_, Some(at)) => Some((
                "Confirmed",
                b.confirmed_by_user_id,
                b.confirmed_by_impersonator_id,
                at,
            )),
            (Some(conf), None) => Some((
                "Last confirmation",
                Some(conf.imported_by_user_id),
                conf.imported_by_impersonator_id,
                conf.imported_at.as_str(),
            )),
            (None, None) => None,
        };
        if let Some((title, user, impersonator, at)) = confirmed {
            summary.push(bilibi_ui::Fact {
                title,
                value: f::actor_at(
                    &display,
                    &people,
                    user,
                    impersonator,
                    Some(at),
                    "payables-batch-confirmed-at",
                    " · ",
                )?,
                ..bilibi_ui::Fact::default()
            });
        }
        if let Some(conf) = &b.confirmation {
            let file_label = if b.confirmations.len() > 1 {
                "Latest confirmation file"
            } else {
                "Confirmation file"
            };
            summary.push(bilibi_ui::Fact {
                title: file_label,
                value: if conf.artifact_id.is_some() {
                    render(DownloadLink {
                        id: "payables-batch-confirmation-download",
                        href: format!("/finance/payables/payment-batches/{}/confirmation", b.id),
                        name: conf.file_name.clone(),
                    })?
                } else {
                    Html::text(&conf.file_name)
                },
                ..bilibi_ui::Fact::default()
            });
            if b.confirmations.len() > 1 {
                summary.push(f::fact(
                    "Confirmation imports",
                    &b.confirmations.len().to_string(),
                ));
            }
        }
        if let (Some(user), Some(at)) = (b.cancelled_by_user_id, b.cancelled_at.as_deref()) {
            summary.push(bilibi_ui::Fact {
                title: "Cancelled",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(user),
                    b.cancelled_by_impersonator_id,
                    Some(at),
                    "payables-batch-cancelled-at",
                    " · ",
                )?,
                ..bilibi_ui::Fact::default()
            });
            summary.push(f::fact("Reason", f::optional(&b.cancel_reason)));
        }

        let here = format!("/finance/payables/payment-batches/{}", b.id);
        let mut has_actions = false;
        let mut rows = Vec::with_capacity(b.items.len());
        for item in &b.items {
            let bank_info = match (&item.bank_reference, &item.confirmation_detail) {
                (Some(r), Some(d)) => format!("{r} · {d}"),
                (Some(r), None) => r.clone(),
                (None, Some(d)) => d.clone(),
                (None, None) => "—".into(),
            };
            let mut rejected_by = Html::EMPTY;
            if let Some(user) = item.rejected_by_user_id {
                rejected_by.push(&Html::text(
                    &people.who(Some(user), item.rejected_by_impersonator_id),
                ));
                if let Some(at) = item.confirmed_at.as_deref() {
                    let id = format!("payables-batch-item-{}-rejected-at", item.line_number);
                    rejected_by.push(&Html::text(" · "));
                    rejected_by.push(&f::day(&display, &id, at)?);
                }
            }
            let mut row = FlexRow::new(item.line_number.to_string());
            let action = if !self.can_batch {
                None
            } else if item.status == "exported" {
                Some(("x-circle", "Rejected by the bank", "reject"))
            } else if item.rejected_by_user_id.is_some()
                && !item.reversed
                && !item.blocks_standalone_undo()
            {
                Some(("arrow-uturn-left", "Undo rejection", "undo_reject"))
            } else {
                None
            };
            if let Some((icon, label, action)) = action {
                has_actions = true;
                row.actions = render(IconButton {
                    id: &format!("payables-batch-item-{}-{action}", item.line_number),
                    href: &format!("{here}?{RECORD_DO}={action}&payment={}", item.payment_id),
                    aria_label: &format!("{label}: payment #{}", item.payment_number),
                    title: label,
                    class: "ui-named-action",
                    ..IconButton::new(icon, label)
                })?;
            }
            let mut status = f::batch_item_status(&item.status)?;
            if affected_export {
                if let Some(reason) = item.export_blocker() {
                    status.push(&Html::text(&format!(" · Payment {reason}")));
                }
            }
            row.dom_id = Some(format!("payables-batch-item-{}", item.line_number));
            rows.push(
                row.cell("line", Cell::text(item.line_number.to_string()))
                    .slot(
                        "payment",
                        render(PaymentLink {
                            request_id: item.request_id,
                            text: format!(
                                "#{} (Req #{})",
                                item.payment_number, item.request_number
                            ),
                        })?,
                    )
                    .cell("party", Cell::text(&item.party_name))
                    .cell("party_code", Cell::text(&item.party_code))
                    .cell(
                        "reference",
                        Cell::text(f::optional(&item.payment_reference)),
                    )
                    .slot(
                        "amount",
                        render(Tabular {
                            text: super::fx::format_amount_pair(
                                item.amount,
                                batch_units,
                                &item.currency_code,
                                item.functional_amount,
                                self.units,
                                &self.book_currency,
                                true,
                            ),
                        })?,
                    )
                    .slot("status", status)
                    .slot(
                        "bank_reference",
                        render(BankResponse {
                            text: bank_info,
                            rejected_by,
                        })?,
                    ),
            );
        }
        // On a phone the bank's answer shows once there is one: a rejected
        // payment needs its reason beside it.
        let answered = b.items.iter().any(|i| i.confirmed_at.is_some());
        let phone: &[&str] = if answered {
            &["party", "payment", "amount", "status", "bank_reference"]
        } else {
            &["party", "payment", "amount", "status"]
        };
        let mut table =
            FlexTable::new(&self.items.id, self.items.flex_columns(), rows).phone_columns(phone);
        table.event = "items_grid";
        table.caption = "Supplier payments in batch";
        table.actions = has_actions;
        table.framed = false;
        table.zoom = self.items.zoom;
        table.suggestions = self.items.flex_suggestions();

        let title = format!("Payment batch #{}", b.batch_number);
        let subtitle = format!(
            "{} · {} {} · {total}",
            b.format_display_name,
            b.item_count,
            if b.item_count == 1 {
                "payment"
            } else {
                "payments"
            }
        );

        View {
            flash,
            title_actions: f::batch_status(&b.status, b.accepted_count, b.rejected_count)?,
            title: title.clone(),
            subtitle,
            actions: self.header_actions(b, &title, affected_export)?,
            layout: DocumentLayout::render(
                "payables-batch-layout",
                render(Sections {
                    warning: if affected_export {
                        render(Alert {
                            kind: StatusKind::Warning,
                            id: "payables-batch-bank-check",
                            class: "",
                            body: Html::text("Check the marked payments with the bank before sending any payment. Keep this file for reconciliation."),
                        })?
                    } else {
                        Html::EMPTY
                    },
                    details,
                    items: render(table)?,
                })?,
                render(SummaryCard {
                    facts: render(Facts {
                        id: "payables-batch-summary",
                        items: summary,
                    })?,
                })?,
            )?,
            dialog: self.dialogs.render(b, self.units)?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn header_actions(
        &self,
        b: &PaymentBatch,
        subject: &str,
        affected_export: bool,
    ) -> Result<Html> {
        let here = format!("/finance/payables/payment-batches/{}", b.id);
        let mut items = Vec::new();
        if b.export_artifact_id.is_some() {
            items.push(RecordAction::local(
                "arrow-down-tray",
                if affected_export {
                    "Download original file for reconciliation"
                } else {
                    "Download payment file"
                },
                format!("{here}/export"),
            ));
        }
        if self.can_batch
            && (b.status == "draft" || (b.status == "exported" && b.accepted_count.is_none()))
        {
            items.push(RecordAction::here(
                "no-symbol",
                "Cancel batch",
                &here,
                "cancel",
            ));
        }
        let primary = if self.can_batch && b.status == "draft" {
            Some(render(Button {
                id: "payables-batch-export",
                button_type: "button",
                event: "open_export",
                variant: ButtonVariant::Primary,
                body: Html::text("Export payment file"),
                ..Button::default()
            })?)
        } else if self.can_batch
            && (b.status == "exported"
                || (b.status == "confirmed"
                    && b.items
                        .iter()
                        .any(crate::PaymentBatchItem::can_replace_manual_rejection)))
        {
            Some(render(Button {
                id: "payables-batch-confirm",
                button_type: "button",
                event: "open_confirm",
                variant: ButtonVariant::Primary,
                body: Html::text("Import bank confirmation"),
                ..Button::default()
            })?)
        } else {
            None
        };
        RecordActions::render(
            render(BackLink {
                href: BATCHES_HREF,
                id: "payables-batch-back",
                title: "Back to payment batches",
                ..BackLink::default()
            })?,
            "payables-batch-actions",
            subject,
            items,
            primary,
        )
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<bool> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        match event {
            "clear-flash" => {
                if self
                    .flash
                    .as_ref()
                    .is_some_and(|(kind, _)| v["key"].as_str() == Some(kind.name()))
                {
                    self.flash = None;
                }
                Ok(false)
            }
            "items_grid" => {
                self.items.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                Ok(false)
            }
            _ => {
                if matches!(
                    event,
                    "open_export"
                        | "open_confirm"
                        | "open_cancel"
                        | "open_reject"
                        | "open_undo_reject"
                ) {
                    self.flash = None;
                }
                match self
                    .dialogs
                    .handle_event(
                        &self.pages,
                        db,
                        scope,
                        credential,
                        self.id,
                        self.can_batch,
                        event,
                        v,
                    )
                    .await?
                {
                    DialogOutcome::Stay => Ok(false),
                    DialogOutcome::Completed(msg) => {
                        self.flash = Some((StatusKind::Success, msg));
                        Ok(true)
                    }
                    DialogOutcome::Changed => Ok(true),
                }
            }
        }
    }
}

impl LiveState<Scope, Error> for BatchPage {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            let reload = match r.input {
                LiveInput::Refresh => true,
                LiveInput::Params(query) => {
                    self.requested = requested(query);
                    true
                }
                LiveInput::Event(v) => {
                    let event = v["type"].as_str();
                    if matches!(
                        event,
                        Some("clear-flash" | "open_export" | "open_confirm" | "open_cancel")
                    ) {
                        self.event(r.db, r.scope, r.credential, v).await?
                    } else {
                        let shown = self.flash.take();
                        let prev_err = self.dialogs.error().map(str::to_owned);
                        let done = self.event(r.db, r.scope, r.credential, v).await;
                        notice = self.flash.clone().or_else(|| {
                            let cur = self.dialogs.error();
                            (cur.is_some()
                                && (cur != prev_err.as_deref()
                                    || matches!(
                                        event,
                                        Some(
                                            "preview_export"
                                                | "export_payment_batch"
                                                | "preview_confirmation"
                                                | "confirm_payment_batch"
                                                | "cancel_payment_batch"
                                                | "reject_batch_payment"
                                                | "undo_batch_rejection"
                                        )
                                    )))
                            .then(|| (StatusKind::Error, cur.unwrap_or_default().to_owned()))
                        });
                        self.flash = self.flash.clone().or(shown);
                        done?
                    }
                }
            };
            if reload {
                self.reload(r.db, r.scope).await?;
            }
            self.open_requested(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                notice,
                ..LiveBody::default()
            })
        })
    }

    fn uploads(&mut self) -> Option<&mut Uploads> {
        Some(self.dialogs.uploads_mut())
    }
}

fn requested(query: &HashMap<String, String>) -> Option<(String, Option<i64>)> {
    let payment_id = params::positive_id(query.get("payment").map(String::as_str));
    RecordActions::requested(query).map(|action| (action, payment_id))
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-payment-batch", variant=bilibi_ui::PageVariant::Detail) %}{% call ui::header(subtitle=subtitle, title_actions=title_actions, actions=actions) %}{{ title }}{% endcall %}{{ layout|safe }}{% if let Some(dialog) = dialog %}{{ dialog|safe }}{% endif %}{% endcall %}"#,
    ext = "html"
)]
struct View<'a> {
    flash: FlashMap<'a>,
    title_actions: Html,
    title: String,
    subtitle: String,
    actions: Html,
    layout: Html,
    dialog: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-payment-batch", variant=bilibi_ui::PageVariant::Detail) %}{{ missing|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Missing<'a> {
    flash: FlashMap<'a>,
    missing: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{{ warning|safe }}{% call ui::card(id="payables-batch-details", role="region", labelledby="payables-batch-details-heading") %}{% call ui::section_heading(id="payables-batch-details-heading", title="Batch details") %}{% endcall %}{{ details|safe }}{% endcall %}{% call ui::card(id="payables-batch-items", inner_class="p-0", role="region", labelledby="payables-batch-items-heading") %}{% call ui::section_heading(id="payables-batch-items-heading", title="Supplier payments", class="p-5 pb-0") %}{% endcall %}{{ items|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Sections {
    warning: Html,
    details: Html,
    items: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-batch-summary-card", role="region", labelledby="payables-batch-summary-heading") %}{% call ui::section_heading(id="payables-batch-summary-heading", title="Summary") %}{% endcall %}{{ facts|safe }}{% endcall %}"#,
    ext = "html"
)]
struct SummaryCard {
    facts: Html,
}

#[derive(Template)]
#[template(
    source = r#"<a id="{{ id }}" href="{{ href }}" class="text-action hover:underline">{{ name }}</a>"#,
    ext = "html"
)]
struct DownloadLink {
    id: &'static str,
    href: String,
    name: String,
}

#[derive(Template)]
#[template(
    source = r#"<a href="/finance/payables/payments/{{ request_id }}" data-record-link class="font-medium whitespace-nowrap text-action hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct PaymentLink {
    request_id: i64,
    text: String,
}

/// What the bank said about a line, and who marked it rejected when no bank
/// file did.
#[derive(Template)]
#[template(
    source = r#"<div>{{ text }}</div>{% if !rejected_by.is_empty() %}<div class="text-xs text-ink-muted">{{ rejected_by|safe }}</div>{% endif %}"#,
    ext = "html"
)]
struct BankResponse {
    text: String,
    rejected_by: Html,
}

#[derive(Template)]
#[template(
    source = r#"<span class="whitespace-nowrap tabular-nums">{{ text }}</span>"#,
    ext = "html"
)]
struct Tabular {
    text: String,
}
