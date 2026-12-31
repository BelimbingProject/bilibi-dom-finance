//! Bookkeeping controls (controlled bookkeeping and separation of duties) on
//! the Book page: toggles, reason modals, and writes through the shared ledger
//! contracts.
use super::super::denied;
use super::*;

#[derive(Clone, Copy)]
pub(super) enum ControlDialog {
    ControlledOff,
    /// `takes_three` is the number the company keeps for requiring again.
    Separation {
        required: bool,
        takes_three: bool,
    },
}

/// Buttons that lead from a control to where it is acted on, in one row.
#[derive(askama::Template)]
#[template(
    source = r#"<div id="{{ id }}" class="ui-before flex flex-wrap items-center gap-2">{{ body }}</div>"#,
    ext = "html"
)]
struct Links<'a> {
    id: &'a str,
    body: Html,
}

impl Book {
    pub(super) async fn controls_card(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        state: &view::BookState,
    ) -> Result<Html> {
        let can_manage_controlled = self
            .pages
            .allowed(db, scope, MANAGE_CONTROLLED_BOOKKEEPING)
            .await?;
        let can_manage_separation = self
            .pages
            .allowed(db, scope, MANAGE_DUTY_SEPARATION)
            .await?;
        let controlled = state
            .controlled_bookkeeping
            .as_ref()
            .and_then(|c| c.controlled)
            .unwrap_or(true);
        let required = state
            .duty_separation
            .as_ref()
            .and_then(|c| c.required)
            .unwrap_or(true);
        let takes_three = state.duty_separation.as_ref().and_then(|c| c.people) == Some(3);
        let no_fiscal_year = controlled
            && matches!(
                self.pages.years_in(db, scope, self.company).await?,
                Ok(years) if years.is_empty()
            );
        let yes_no = |on: bool, yes: &str, no: &str| -> Result<Html> {
            render(Badge::status(
                if on {
                    BadgeKind::Success
                } else {
                    BadgeKind::Warning
                },
                if on { yes } else { no },
            ))
        };
        let mut controls = render(SectionHeading {
            id: "ledger-book-controls-heading",
            title: "Controls",
            description: if controlled {
                "Entries can only be dated in an open month. Manual journals have separate approval rules."
            } else {
                "Manual journals have separate approval rules."
            },
            ..SectionHeading::default()
        })?;
        controls.push(&render(Facts {
            id: "ledger-book-controls",
            items: vec![
                Fact {
                    title: "Controlled bookkeeping",
                    id: "ledger-book-controlled",
                    value: if can_manage_controlled {
                        render(Toggle {
                            on: controlled,
                            label: "Controlled bookkeeping",
                            id: "controlled-bookkeeping-toggle",
                            event: if controlled { "open_dialog" } else { "turn_on" },
                            name: if controlled { "dialog" } else { "" },
                            value: if controlled { "controlled-off" } else { "" },
                            ..Toggle::default()
                        })?
                    } else {
                        yes_no(controlled, "On", "Off")?
                    },
                },
                Fact {
                    title: "A second person must approve bills, payments and write-offs",
                    id: "ledger-book-separation",
                    value: if can_manage_separation {
                        render(Toggle {
                            on: required,
                            label: "A second person must approve bills, payments and write-offs",
                            id: "duty-separation-toggle",
                            event: "open_dialog",
                            name: "dialog",
                            value: "separation",
                            ..Toggle::default()
                        })?
                    } else {
                        yes_no(required, "Yes", "No")?
                    },
                },
            ],
        })?);
        if required {
            controls.push(&render(Facts {
                id: "ledger-book-payment",
                items: vec![Fact {
                    title: "People to pay a bill",
                    id: "ledger-book-people",
                    value: if can_manage_separation {
                        render(Form {
                            id: "payment-people-form",
                            event: "change_people",
                            change: true,
                            body: render(
                                RadioGroup::in_form(
                                    "payment",
                                    "people",
                                    vec![
                                        Choice::new("Two people: bill approver may pay", "2"),
                                        Choice::new("Three people: bill approver cannot pay", "3"),
                                    ],
                                )
                                .value(if takes_three { "3" } else { "2" })
                                .aria_label("People to pay a bill"),
                            )?,
                            ..Form::default()
                        })?
                    } else {
                        Html::text(if takes_three {
                            "Three people: bill approver cannot pay"
                        } else {
                            "Two people: bill approver may pay"
                        })
                    },
                }],
            })?);
        }
        if no_fiscal_year {
            controls.push(&render(Alert {
                id: "no-fiscal-year",
                kind: StatusKind::Warning,
                class: "ui-before",
                body: Html::text(
                    "No fiscal year is open, so no entry can be posted yet. Open the first fiscal year to start.",
                ),
            })?);
        }
        controls.push(&render(Links {
            id: "controls-links",
            body: {
                let mut links = render(Button {
                    id: "controls-fiscal-years",
                    href: "/finance/ledger/fiscal-years",
                    body: Html::text("Fiscal years"),
                    ..Button::default()
                })?;
                links.push(&render(Button {
                    id: "controls-late-journals",
                    href: "/finance/ledger/journals?entered_late=pending",
                    body: Html::text(&self.awaiting_review_label(db, scope).await?),
                    ..Button::default()
                })?);
                links
            },
        })?);
        render(Card {
            id: "ledger-book-controls-card",
            role: "region",
            labelledby: "ledger-book-controls-heading",
            body: controls,
            ..Card::default()
        })
    }

    /// The button's words, with how many entries wait in the queue it opens.
    async fn awaiting_review_label(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        const LABEL: &str = "Entries awaiting review";
        // The queue lists the current company, so another company's count
        // would not match what the button opens.
        if Pages::company(scope) != Some(self.company) {
            return Ok(LABEL.into());
        }
        let queue = self
            .pages
            .read_in(
                db,
                scope,
                self.company,
                "finance.ledger.journals.list",
                json!({"review": "pending", "page_size": 100}),
            )
            .await?;
        let Read::Found(value) = queue else {
            return Ok(LABEL.into());
        };
        let count = value["records"].as_array().map_or(0, Vec::len);
        Ok(match count {
            0 => LABEL.into(),
            _ if value["more"] == true => format!("{LABEL} ({count}+)"),
            _ => format!("{LABEL} ({count})"),
        })
    }

    pub(super) fn control_dialog_view(&self, company_name: &str) -> Result<Html> {
        let Some(dialog) = self.control_dialog else {
            return Ok(Html::EMPTY);
        };
        let (prefix, title, description, submit, label, variant, field_label, required) =
            match dialog {
                ControlDialog::ControlledOff => (
                    "controlled-off",
                    "Turn off controlled bookkeeping",
                    "Entries may then post into a date no fiscal period covers, after the last year. The change is listed in the approval exceptions for an independent reviewer, with this reason.",
                    "turn_off",
                    "Turn off",
                    ButtonVariant::Danger,
                    "Reason (1 to 500 characters)",
                    true,
                ),
                ControlDialog::Separation {
                    required: false,
                    takes_three,
                } => (
                    "duty-separation",
                    "Turn separation of duties off",
                    if takes_three {
                        "Whoever prepares a record may then approve it. Whoever records or approves a bill may then approve its payment. Each such approval is listed under Approval exceptions with this reason, for someone independent to review."
                    } else {
                        "Whoever prepares a record may then approve it. Whoever records a bill may then approve its payment. Each such approval is listed under Approval exceptions with this reason, for someone independent to review."
                    },
                    "change_separation",
                    "Turn off",
                    ButtonVariant::Primary,
                    "Reason (1 to 500 characters)",
                    true,
                ),
                ControlDialog::Separation {
                    required: true,
                    takes_three,
                } => (
                    "duty-separation",
                    "Require separation of duties again",
                    if takes_three {
                        "Nobody may then approve, post, or finalise a record they prepared, or approve a payment for a bill they recorded or approved."
                    } else {
                        "Nobody may then approve, post, or finalise a record they prepared, or approve a payment for a bill they recorded."
                    },
                    "change_separation",
                    "Require again",
                    ButtonVariant::Primary,
                    "Reason (optional)",
                    false,
                ),
            };
        let field = Field::in_form("dialog", "text")
            .id(format!("{prefix}-reason"))
            .label(field_label)
            .kind(InputKind::Textarea)
            .value(&self.control_text)
            .attr("maxlength", "500");
        let field = if required { field.required() } else { field };
        let mut actions = render(Button {
            id: &format!("{prefix}-close"),
            button_type: "button",
            event: "close_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: &format!("{prefix}-confirm"),
            button_type: "button",
            event: submit,
            variant,
            working: "Saving…",
            body: Html::text(label),
            ..Button::default()
        })?);
        let form = render(Form {
            id: &format!("{prefix}-form"),
            event: "control_text",
            change: true,
            class: "ui-before",
            body: render(field)?,
            actions: dialog_actions(actions)?,
        })?;
        render(Modal {
            id: &format!("{prefix}-modal"),
            title,
            description: &format!("{company_name} · {description}"),
            cancel_event: "close_dialog",
            body: form,
            flash: Some(self.flash.map()),
            ..Modal::default()
        })
    }

    pub(super) async fn control_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        match event {
            "close_dialog" => {
                self.control_dialog = None;
                self.control_text.clear();
            }
            "control_text" => {
                if let Some(text) = value["dialog[text]"].as_str() {
                    self.control_text = text.into();
                }
            }
            "open_dialog" => match value["dialog"].as_str() {
                Some("controlled-off") => {
                    if !self
                        .pages
                        .allowed(db, scope, MANAGE_CONTROLLED_BOOKKEEPING)
                        .await?
                    {
                        self.flash.error(denied());
                        return Ok(());
                    }
                    self.flash = Flash::default();
                    self.control_dialog = Some(ControlDialog::ControlledOff);
                    self.control_text.clear();
                }
                Some("separation") => {
                    if !self
                        .pages
                        .allowed(db, scope, MANAGE_DUTY_SEPARATION)
                        .await?
                    {
                        self.flash.error(denied());
                        return Ok(());
                    }
                    let (current, takes_three) =
                        match self.pages.book_in(db, scope, self.company).await? {
                            Ok(state) => (
                                state
                                    .duty_separation
                                    .as_ref()
                                    .and_then(|c| c.required)
                                    .unwrap_or(true),
                                state.duty_separation.as_ref().and_then(|c| c.people) == Some(3),
                            ),
                            Err(_) => {
                                self.flash
                                    .error("Nothing was changed. Reload the page and try again.");
                                return Ok(());
                            }
                        };
                    self.flash = Flash::default();
                    self.control_dialog = Some(ControlDialog::Separation {
                        required: !current,
                        takes_three,
                    });
                    self.control_text.clear();
                }
                _ => {}
            },
            "turn_on" => {
                if !self
                    .pages
                    .allowed(db, scope, MANAGE_CONTROLLED_BOOKKEEPING)
                    .await?
                {
                    self.flash.error(denied());
                    return Ok(());
                }
                match self
                    .pages
                    .submit_in(
                        db,
                        scope,
                        self.company,
                        credential,
                        "turn_on",
                        "finance.ledger.controlled_bookkeeping.set",
                        json!({"controlled": true}),
                    )
                    .await?
                {
                    Ok(_) => {
                        self.control_dialog = None;
                        self.control_text.clear();
                        self.flash.success(
                            "Bookkeeping is controlled: entries need an open fiscal period.",
                        );
                    }
                    Err(failure) => self.flash.error(failure.text("Controlled bookkeeping")),
                }
            }
            "turn_off" => {
                if !self
                    .pages
                    .allowed(db, scope, MANAGE_CONTROLLED_BOOKKEEPING)
                    .await?
                {
                    self.control_dialog = None;
                    self.control_text.clear();
                    self.flash.error(denied());
                    return Ok(());
                }
                if !matches!(self.control_dialog, Some(ControlDialog::ControlledOff)) {
                    return Ok(());
                }
                let text = match value.get("dialog[text]") {
                    Some(Value::String(text)) => text.clone(),
                    None => self.control_text.clone(),
                    _ => {
                        self.flash
                            .error("Nothing was changed. Reload the page and try again.");
                        return Ok(());
                    }
                };
                self.control_text = text.clone();
                match self
                    .pages
                    .submit_in(
                        db,
                        scope,
                        self.company,
                        credential,
                        "turn_off",
                        "finance.ledger.controlled_bookkeeping.set",
                        json!({"controlled": false, "reason": text}),
                    )
                    .await?
                {
                    Ok(_) => {
                        self.control_dialog = None;
                        self.control_text.clear();
                        self.flash.success(
                            "Bookkeeping is not controlled; the change is listed as an override.",
                        );
                    }
                    Err(Failure::Refused(refusal)) if !refusal.field("reason").is_empty() => {
                        self.flash.error("Give a reason of 1 to 500 characters.");
                    }
                    Err(failure) => {
                        self.control_dialog = None;
                        self.control_text.clear();
                        self.flash.error(failure.text("Controlled bookkeeping"));
                    }
                }
            }
            "change_people" => {
                let Some(people) = value["payment[people]"]
                    .as_str()
                    .and_then(|people| people.parse::<i16>().ok())
                else {
                    return Ok(());
                };
                if !self
                    .pages
                    .allowed(db, scope, MANAGE_DUTY_SEPARATION)
                    .await?
                {
                    self.flash.error(denied());
                    return Ok(());
                }
                match self
                    .pages
                    .submit_in(
                        db,
                        scope,
                        self.company,
                        credential,
                        "change_people",
                        "finance.ledger.duty_separation.set",
                        json!({"people": people}),
                    )
                    .await?
                {
                    Ok(_) => self.flash.success(if people == 3 {
                        "Three people are now needed to pay a bill."
                    } else {
                        "Two people are now needed to pay a bill."
                    }),
                    Err(Failure::Refused(refusal)) if !refusal.field("required").is_empty() => {
                        self.flash
                            .error("Nothing was changed. Reload the page and try again.");
                    }
                    Err(failure) => self.flash.error(failure.text("Separation of duties")),
                }
            }
            "change_separation" => {
                if !self
                    .pages
                    .allowed(db, scope, MANAGE_DUTY_SEPARATION)
                    .await?
                {
                    self.control_dialog = None;
                    self.control_text.clear();
                    self.flash.error(denied());
                    return Ok(());
                }
                let Some(ControlDialog::Separation { required, .. }) = self.control_dialog else {
                    return Ok(());
                };
                let text = match value.get("dialog[text]") {
                    Some(Value::String(text)) => text.clone(),
                    None => self.control_text.clone(),
                    _ => {
                        self.flash
                            .error("Nothing was changed. Reload the page and try again.");
                        return Ok(());
                    }
                };
                self.control_text = text.clone();
                match self
                    .pages
                    .submit_in(
                        db,
                        scope,
                        self.company,
                        credential,
                        "change_separation",
                        "finance.ledger.duty_separation.set",
                        json!({"required": required, "reason": text}),
                    )
                    .await?
                {
                    Ok(res) => {
                        let required = res["result"]["record"]["required"]
                            .as_bool()
                            .unwrap_or(required);
                        self.control_dialog = None;
                        self.control_text.clear();
                        self.flash.success(if required {
                            "Separation of duties is required again."
                        } else {
                            "Separation of duties is off; same-person approvals are listed under Approval exceptions."
                        });
                    }
                    Err(Failure::Refused(refusal)) if !refusal.field("reason").is_empty() => {
                        self.flash.error("Give a reason of 1 to 500 characters.");
                    }
                    Err(failure) => {
                        self.control_dialog = None;
                        self.control_text.clear();
                        self.flash.error(failure.text("Separation of duties"));
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
}
