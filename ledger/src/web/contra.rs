//! Contra settlement detail page and atomic reversal modal.
use super::{
    account_name, contras::INDEX, dialog_actions, error_text, event_type, instant, no_company,
    render, shell, unavailable, view, Announce, EntryLink, Failure, Flash, Pages, Read, Refusal,
    Review,
};
use crate::{
    dates, Contra, DocumentLayout, MinorUnits, Money, People, RecordAction, RecordActions,
    POST_ENTRIES,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, BackLink, Badge, BadgeKind, Button, ButtonVariant, Card, EmptyState, Fact,
    Facts, Field, Form, Header, Html, InputKind, Modal, PageVariant, SectionHeading, StatusKind,
};
use rust_decimal::Decimal;
use serde_json::json;

#[derive(Default)]
struct ReverseDraft {
    reversal_date: String,
    reason: String,
    refusal: Refusal,
    notice: String,
    preview: Option<Review>,
}

pub(super) struct ContraPage {
    pages: Pages,
    id: i64,
    flash: Flash,
    accounts: Vec<view::Account>,
    can_post: bool,
    company_name: String,
    reverse: Option<ReverseDraft>,
    ask_reverse: bool,
}

impl ContraPage {
    pub(super) fn new(
        pages: Pages,
        id: i64,
        query: &std::collections::HashMap<String, String>,
    ) -> Self {
        Self {
            pages,
            id,
            flash: Flash::default(),
            accounts: Vec::new(),
            can_post: false,
            company_name: String::new(),
            reverse: None,
            ask_reverse: RecordActions::requested(query).as_deref() == Some("reverse"),
        }
    }

    async fn open_reverse(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        c: &Contra,
    ) -> Result<()> {
        if c.reversal.is_some() || !self.can_post {
            return Ok(());
        }
        let today = self.pages.today(db, scope).await?.to_string();
        let default_date = if today.as_str() >= c.contra_date.as_str() {
            today
        } else {
            c.contra_date.clone()
        };
        self.reverse = Some(ReverseDraft {
            reversal_date: default_date,
            ..ReverseDraft::default()
        });
        Ok(())
    }

    fn simple(&self, title: &str, body: Html) -> Result<LiveBody> {
        let mut page = render(Header {
            title: Html::text(title),
            subtitle: &self.company_name,
            ..Header::default()
        })?;
        page.push(&body);
        Ok(LiveBody {
            html: shell("ledger-contra-page", PageVariant::Detail, &self.flash, page)?,
            ..LiveBody::default()
        })
    }

    fn account_html(&self, id: i64) -> Result<Html> {
        match self.accounts.iter().find(|a| a.id == id) {
            Some(a) => account_name(a),
            None => Ok(Html::text(&format!("Account #{id}"))),
        }
    }

    fn reverse_modal(&self, draft: &ReverseDraft, book_units: Option<MinorUnits>) -> Result<Html> {
        let errors = |name: &str| -> Vec<String> {
            draft
                .refusal
                .field(name)
                .iter()
                .map(|m| error_text(name, m))
                .collect()
        };
        let mut body = Html::EMPTY;
        let mut messages = draft.refusal.alert(&["reversal_date", "reason"]);
        if !draft.notice.is_empty() {
            messages.push(draft.notice.clone());
        }
        if !messages.is_empty() {
            body.push(&render(Alert {
                id: "ledger-contra-reverse-notice",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&messages.join(" ")),
            })?);
        }
        body.push(&render(
            Field::in_form("reverse_contra", "reversal_date")
                .id("ledger-contra-reverse-date")
                .label("Reversal date")
                .kind(InputKind::Date)
                .value(&draft.reversal_date)
                .required()
                .errors(errors("reversal_date")),
        )?);
        body.push(&render(
            Field::in_form("reverse_contra", "reason")
                .id("ledger-contra-reverse-reason")
                .label("Reason")
                .kind(InputKind::Textarea)
                .value(&draft.reason)
                .required()
                .attr("maxlength", "500")
                .errors(errors("reason")),
        )?);

        if let Some(review) = &draft.preview {
            let mut rows = Vec::new();
            for (idx, line) in review.facts["posting"]["entry"]["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let acc_id = line["account_id"].as_i64().unwrap_or(0);
                let fmt = |k: &str| {
                    let d = line[k]
                        .as_str()
                        .unwrap_or("0")
                        .parse::<Decimal>()
                        .unwrap_or(Decimal::ZERO);
                    if d.is_zero() {
                        "—".into()
                    } else {
                        Money::display_decimal(d, book_units)
                    }
                };
                rows.push(PreviewLine {
                    key: format!("{idx}"),
                    account: self.account_html(acc_id)?,
                    debit: fmt("debit"),
                    credit: fmt("credit"),
                });
            }
            body.push(&render(PreviewBox { rows })?);
        }

        let mut actions = render(Button {
            event: "close_reverse",
            button_type: "button",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "ledger-contra-reverse-preview",
            event: "preview_reverse_contra",
            button_type: "button",
            body: Html::text("Preview"),
            working: "Previewing…",
            ..Button::default()
        })?);
        actions.push(&render(Button {
            id: "ledger-contra-reverse-submit",
            event: "reverse_contra",
            button_type: "button",
            variant: ButtonVariant::Primary,
            body: Html::text("Reverse contra"),
            working: "Reversing…",
            ..Button::default()
        })?);

        render(Modal {
            id: "contra-reverse-modal",
            title: "Reverse contra settlement",
            description: "The ledger posts an offsetting reversal journal entry and restores both the invoice and bill balances together.",
            cancel_event: "close_reverse",
            body: render(Form {
                id: "ledger-contra-reverse-form",
                event: "change_reverse",
                change: true,
                class: "mt-4",
                body,
                actions: dialog_actions(actions)?,
            })?,
            ..Modal::default()
        })
    }

    async fn view(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<LiveBody> {
        if Pages::company(scope).is_none() {
            return self.simple("Contra settlement", no_company("ledger-contra-no-company")?);
        }
        self.can_post = self.pages.allowed(db, scope, POST_ENTRIES).await?;
        self.company_name = self.pages.company_name(db, scope).await?;
        let c: Contra = match self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.contra.get",
                json!({"contra_id": self.id}),
            )
            .await?
        {
            Read::Found(v) => match view::parse(v) {
                Some(c) => c,
                None => {
                    return self.simple(
                        "Contra settlement",
                        unavailable(
                            "ledger-contra-refused",
                            "this contra settlement",
                            &Read::Failed,
                        )?,
                    );
                }
            },
            Read::Failed | Read::Refused(_) => {
                return self.simple(
                    "Contra settlement",
                    render(
                        EmptyState::missing(
                            "This contra settlement does not exist",
                            "It may belong to another company. Go back to Contra settlements.",
                        )
                        .id("ledger-contra-missing"),
                    )?,
                );
            }
            other => {
                return self.simple(
                    "Contra settlement",
                    unavailable("ledger-contra-refused", "this contra settlement", &other)?,
                );
            }
        };

        if self.accounts.is_empty() {
            if let Ok(list) = self.pages.chart(db, scope).await? {
                self.accounts = list;
            }
        }
        if self.ask_reverse {
            self.ask_reverse = false;
            self.open_reverse(db, scope, &c).await?;
        }

        let mut mentioned = vec![Some(c.recorded_by_user_id), c.recorded_by_impersonator_id];
        if let Some(rev) = &c.reversal {
            mentioned.push(Some(rev.reversed_by_user_id));
            mentioned.push(rev.reversed_by_impersonator_id);
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let display = self.pages.display(db, scope).await?;

        let u = MinorUnits::new(i64::from(c.currency_minor_units));
        let book_u = self
            .pages
            .book(db, scope)
            .await
            .ok()
            .and_then(|r| r.ok())
            .and_then(|b| b.book)
            .and_then(|b| MinorUnits::new(i64::from(b.minor_units)));

        let foreign = c.currency_code != c.functional_currency_code;
        let fmt_txn = |m: Money| {
            if foreign {
                format!("{} {}", m.display(u), c.currency_code)
            } else {
                m.display(u)
            }
        };
        let fmt_func = |m: Money| format!("{} {}", m.display(book_u), c.functional_currency_code);

        let mut doc_facts = vec![
            Fact {
                title: "Party",
                value: Html::text(&format!("{} ({})", c.party_name, c.party_code)),
                ..Fact::default()
            },
            Fact {
                title: "Contra date",
                value: Html::text(&dates::display_text(&c.contra_date)),
                ..Fact::default()
            },
            Fact {
                title: "Contra amount",
                value: Html::text(&fmt_txn(c.amount)),
                ..Fact::default()
            },
            Fact {
                title: "Receivable invoice settled",
                value: {
                    let mut h = render(TextLink {
                        href: &format!(
                            "/finance/receivables/invoices/{}",
                            c.receivable_document_id
                        ),
                        label: &c.receivable_document_reference,
                    })?;
                    if foreign {
                        h.push(&Html::text(&format!(
                            " ({})",
                            fmt_func(c.functional_receivable_amount)
                        )));
                    }
                    h
                },
                ..Fact::default()
            },
            Fact {
                title: "Payable bill settled",
                value: {
                    let mut h = render(TextLink {
                        href: &format!("/finance/payables/bills/{}", c.payable_document_id),
                        label: &c.payable_document_reference,
                    })?;
                    if foreign {
                        h.push(&Html::text(&format!(
                            " ({})",
                            fmt_func(c.functional_payable_amount)
                        )));
                    }
                    h
                },
                ..Fact::default()
            },
        ];
        if foreign || !c.realized_fx_gain_loss.is_zero() {
            doc_facts.push(Fact {
                title: "Realized FX gain/loss",
                value: Html::text(&fmt_func(c.realized_fx_gain_loss)),
                ..Fact::default()
            });
        }
        if let Some(reference) = &c.reference {
            doc_facts.push(Fact {
                title: "Reference",
                value: Html::text(reference),
                ..Fact::default()
            });
        }
        if let Some(description) = &c.description {
            doc_facts.push(Fact {
                title: "Description",
                value: Html::text(description),
                ..Fact::default()
            });
        }

        let mut doc_body = render(SectionHeading {
            title: "Settlement details",
            ..SectionHeading::default()
        })?;
        doc_body.push(&render(Facts {
            id: "ledger-contra-facts",
            items: doc_facts,
        })?);

        let mut document = render(Card {
            id: "ledger-contra-card",
            body: doc_body,
            ..Card::default()
        })?;

        let mut posting_body = render(SectionHeading {
            title: "Control accounts & journal",
            ..SectionHeading::default()
        })?;
        posting_body.push(&render(Facts {
            id: "ledger-contra-accounts",
            items: vec![
                Fact {
                    title: "Payable account debited",
                    value: self.account_html(c.payable_account_id)?,
                    ..Fact::default()
                },
                Fact {
                    title: "Receivable account credited",
                    value: self.account_html(c.receivable_account_id)?,
                    ..Fact::default()
                },
                Fact {
                    title: "Ledger journal",
                    value: render(EntryLink {
                        id: c.ledger_entry_id,
                        label: &format!("Journal #{}", c.ledger_entry_number),
                    })?,
                    ..Fact::default()
                },
            ],
        })?);
        document.push(&render(Card {
            id: "ledger-contra-posting-card",
            body: posting_body,
            ..Card::default()
        })?);

        if let Some(rev) = &c.reversal {
            let mut rev_body = render(SectionHeading {
                title: "Reversal",
                ..SectionHeading::default()
            })?;
            rev_body.push(&render(Facts {
                id: "ledger-contra-reversal-facts",
                items: vec![
                    Fact {
                        title: "Reversal date",
                        value: Html::text(&dates::display_text(&rev.reversal_date)),
                        ..Fact::default()
                    },
                    Fact {
                        title: "Reason",
                        value: Html::text(&rev.reason),
                        ..Fact::default()
                    },
                    Fact {
                        title: "Reversal journal",
                        value: render(EntryLink {
                            id: rev.ledger_entry_id,
                            label: &format!("Journal #{}", rev.ledger_entry_number),
                        })?,
                        ..Fact::default()
                    },
                    Fact {
                        title: "Reversed",
                        value: actor_stamp(
                            &display,
                            &people,
                            Some(rev.reversed_by_user_id),
                            rev.reversed_by_impersonator_id,
                            &rev.reversed_at,
                            "ledger-contra-reversed-at",
                        )?,
                        ..Fact::default()
                    },
                ],
            })?);
            document.push(&render(Card {
                id: "ledger-contra-reversal-card",
                body: rev_body,
                ..Card::default()
            })?);
        }

        let status = if c.reversal.is_some() {
            render(Badge::status(BadgeKind::Warning, "Reversed"))?
        } else {
            render(Badge::status(BadgeKind::Success, "Posted"))?
        };
        let mut sum_body = render(SectionHeading {
            title: "Summary",
            ..SectionHeading::default()
        })?;
        sum_body.push(&render(Facts {
            id: "ledger-contra-summary-facts",
            items: vec![
                Fact {
                    title: "Status",
                    value: status.clone(),
                    ..Fact::default()
                },
                Fact {
                    title: "Contra amount",
                    value: Html::text(&fmt_txn(c.amount)),
                    ..Fact::default()
                },
                Fact {
                    title: "Date",
                    value: Html::text(&dates::display_text(&c.contra_date)),
                    ..Fact::default()
                },
                Fact {
                    title: "Journal",
                    value: render(EntryLink {
                        id: c.ledger_entry_id,
                        label: &format!("#{}", c.ledger_entry_number),
                    })?,
                    ..Fact::default()
                },
                Fact {
                    title: "Recorded",
                    value: actor_stamp(
                        &display,
                        &people,
                        Some(c.recorded_by_user_id),
                        c.recorded_by_impersonator_id,
                        &c.recorded_at,
                        "ledger-contra-recorded-at",
                    )?,
                    ..Fact::default()
                },
            ],
        })?);
        let summary = render(Card {
            id: "ledger-contra-summary-card",
            body: sum_body,
            ..Card::default()
        })?;

        let back = render(BackLink {
            href: INDEX,
            id: "ledger-contra-back",
            title: "Back to Contra settlements",
            ..BackLink::default()
        })?;
        let mut action_items = Vec::new();
        if c.reversal.is_none() && self.can_post {
            action_items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse contra",
                &format!("{INDEX}/{}", c.id),
                "reverse",
            ));
        }

        let mut page = render(Header {
            title: Html::text(&format!("Contra {}", c.contra_reference)),
            subtitle: &self.company_name,
            title_actions: status,
            actions: RecordActions::render(
                back,
                "ledger-contra-actions",
                &c.contra_reference,
                action_items,
                None,
            )?,
        })?;
        page.push(&render(Announce {
            kind: crate::MODULE,
            record_id: &format!("contra:{}", c.id),
        })?);
        page.push(&DocumentLayout::render(
            "ledger-contra-layout",
            document,
            summary,
        )?);
        if let Some(rev) = &self.reverse {
            page.push(&self.reverse_modal(rev, book_u)?);
        }
        Ok(LiveBody {
            html: shell("ledger-contra-page", PageVariant::Detail, &self.flash, page)?,
            ..LiveBody::default()
        })
    }
}

fn actor_stamp(
    display: &bilibi_datetime::DisplayContext,
    people: &People,
    user: Option<i64>,
    impersonator: Option<i64>,
    at: &str,
    element: &str,
) -> Result<Html> {
    let mut h = Html::text(&people.who(user, impersonator));
    h.push(&Html::text(" · "));
    h.push(&instant(display, at, element)?);
    Ok(h)
}

impl LiveState<Scope, Error> for ContraPage {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh => {}
                LiveInput::Params(query) => {
                    if RecordActions::requested(query).as_deref() == Some("reverse") {
                        self.ask_reverse = true;
                    }
                }
                LiveInput::Event(payload) => match event_type(payload)? {
                    "clear-flash" => self.flash.dismiss(payload),
                    "open_dialog" if payload["dialog"] == "reverse" => {
                        self.ask_reverse = true;
                    }
                    "close_reverse" => self.reverse = None,
                    "change_reverse" => {
                        let values = params::form_values_checked(
                            payload,
                            "reverse_contra",
                            params::FIELD_LIMIT,
                        )
                        .map_err(Error::refused)?;
                        if let Some(rev) = &mut self.reverse {
                            if let Some(d) = values.get("reversal_date") {
                                rev.reversal_date = d.clone();
                            }
                            if let Some(reason) = values.get("reason") {
                                rev.reason = reason.clone();
                            }
                            rev.preview = None;
                            rev.refusal = Refusal::default();
                            rev.notice.clear();
                        }
                    }
                    "preview_reverse_contra" => {
                        let values = params::form_values_checked(
                            payload,
                            "reverse_contra",
                            params::FIELD_LIMIT,
                        )
                        .map_err(Error::refused)?;
                        if let Some(rev) = &mut self.reverse {
                            if let Some(d) = values.get("reversal_date") {
                                rev.reversal_date = d.clone();
                            }
                            if let Some(reason) = values.get("reason") {
                                rev.reason = reason.clone();
                            }
                            let input = json!({
                                "contra_id": self.id,
                                "reversal_date": rev.reversal_date.trim(),
                                "reason": rev.reason.trim(),
                            });
                            match self
                                .pages
                                .review(
                                    r.db,
                                    r.scope,
                                    r.credential,
                                    "preview_reverse_contra",
                                    "finance.ledger.contra.reverse",
                                    input,
                                )
                                .await?
                            {
                                Ok(review) => {
                                    rev.preview = Some(review);
                                    rev.refusal = Refusal::default();
                                    rev.notice.clear();
                                }
                                Err(Failure::Refused(refusal)) => {
                                    rev.preview = None;
                                    rev.refusal = refusal;
                                }
                                Err(other) => {
                                    rev.preview = None;
                                    rev.notice = other.text("Contra reversal");
                                }
                            }
                        }
                    }
                    "reverse_contra" => {
                        let values = params::form_values_checked(
                            payload,
                            "reverse_contra",
                            params::FIELD_LIMIT,
                        )
                        .map_err(Error::refused)?;
                        if let Some(rev) = &mut self.reverse {
                            if let Some(d) = values.get("reversal_date") {
                                rev.reversal_date = d.clone();
                            }
                            if let Some(reason) = values.get("reason") {
                                rev.reason = reason.clone();
                            }
                            let input = json!({
                                "contra_id": self.id,
                                "reversal_date": rev.reversal_date.trim(),
                                "reason": rev.reason.trim(),
                            });
                            match self
                                .pages
                                .submit(
                                    r.db,
                                    r.scope,
                                    r.credential,
                                    "reverse_contra",
                                    "finance.ledger.contra.reverse",
                                    input,
                                )
                                .await?
                            {
                                Ok(_) => {
                                    self.reverse = None;
                                    self.flash.success("Reversed contra settlement.");
                                }
                                Err(Failure::Refused(refusal)) => rev.refusal = refusal,
                                Err(other) => rev.notice = other.text("Contra reversal"),
                            }
                        }
                    }
                    _ => {}
                },
            }
            self.view(r.db, r.scope).await.map(|b| self.flash.finish(b))
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<a href="{{ href }}" class="text-link hover:underline">{{ label }}</a>"#,
    ext = "html"
)]
struct TextLink<'a> {
    href: &'a str,
    label: &'a str,
}

#[derive(Template)]
#[template(
    source = r#"<div id="ledger-contra-reverse-preview-box" class="mt-4 border-t border-line pt-3"><p class="mb-2 text-sm font-semibold text-ink-strong">Reversal journal preview</p><div class="overflow-x-auto"><table class="w-full text-sm"><thead><tr class="border-b border-line text-left text-ink-muted"><th class="py-1 px-3">Account</th><th class="py-1 px-3 text-right">Debit</th><th class="py-1 px-3 text-right">Credit</th></tr></thead><tbody>{% for r in rows %}<tr data-key="{{ r.key }}" class="border-b border-line"><td class="py-1 px-3">{{ r.account|safe }}</td><td class="py-1 px-3 text-right tabular-nums">{{ r.debit }}</td><td class="py-1 px-3 text-right tabular-nums">{{ r.credit }}</td></tr>{% endfor %}</tbody></table></div></div>"#,
    ext = "html"
)]
struct PreviewBox {
    rows: Vec<PreviewLine>,
}

struct PreviewLine {
    key: String,
    account: Html,
    debit: String,
    credit: String,
}
