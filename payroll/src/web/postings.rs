//! The Payroll and claims page: runs and claims from the People copy with
//! their standing in the books, the postings made with their journals linked,
//! and the reversal dialog.
use super::*;

impl State {
    pub(super) async fn postings_parts(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<Vec<Html>> {
        let mut parts = Vec::new();
        let mut settled = std::collections::HashSet::new();
        if self.pages.payroll.people_available() {
            parts.extend(self.source_parts(db, scope, &mut settled).await?);
        } else {
            parts.push(render(
                EmptyState::missing(
                    "No payroll connected",
                    "Payroll runs and staff claims appear here when payroll is in use.",
                )
                .id("payroll-source-unavailable"),
            )?);
        }
        let payroll = self.pages.payroll.clone();
        let company = company(scope)?;
        let can_post = self.allowed(db, scope, POST_POSTINGS).await?;
        let postings = payroll.list_postings(db, scope, company).await;
        let body = match postings {
            Err(_) => render(
                EmptyState::forbidden("view payroll postings").id("payroll-postings-unavailable"),
            )?,
            Ok(postings) => {
                let places = payroll
                    .ledger
                    .get_book(db, scope, company)
                    .await
                    .map(|b| b.minor_units.get())
                    .unwrap_or(2);
                let mut rows = Vec::new();
                for posting in postings {
                    let source = match posting.source_kind.as_str() {
                        "payroll_run" => "Payroll run",
                        "claim_settlement" => "Settlement",
                        _ => "Claim",
                    };
                    let mut row = row(
                        &format!("payroll-posting-{}", posting.id),
                        &[
                            ("source", format!("{source} {}", posting.source_reference)),
                            (
                                "date",
                                bilibi_finance_ledger::dates::display_text(&posting.entry_date),
                            ),
                            (
                                "total",
                                format!(
                                    "{} {}",
                                    posting.total.parse::<Decimal>().map_or_else(
                                        |_| "—".into(),
                                        |amount| {
                                            Money::display_decimal(
                                                amount,
                                                MinorUnits::new(i64::from(places)),
                                            )
                                        },
                                    ),
                                    posting.currency_code
                                ),
                            ),
                            (
                                "reason",
                                posting
                                    .reversal
                                    .as_ref()
                                    .map_or("—".into(), |r| r.reason.clone()),
                            ),
                        ],
                    );
                    row = row.slot(
                        "entry",
                        EntryLink::html(Some(posting.entry_id), Some(posting.entry_number))?,
                    );
                    row = row.slot(
                        "standing",
                        match &posting.reversal {
                            None => render(Badge::status(BadgeKind::Success, "Posted"))?,
                            Some(r) => {
                                let mut html =
                                    render(Badge::status(BadgeKind::Warning, "Reversed"))?;
                                html.push(&Html::text(" by "));
                                html.push(&EntryLink::html(
                                    Some(r.entry_id),
                                    Some(r.entry_number),
                                )?);
                                html
                            }
                        },
                    );
                    if can_post && posting.reversal.is_none() && !settled.contains(&posting.id) {
                        row.actions = icon_action(
                            &format!("payroll-reverse-posting-{}", posting.id),
                            "reverse",
                            posting.id,
                            "arrow-uturn-left",
                            &format!("Reverse journal {}", posting.entry_number),
                        )?;
                    }
                    rows.push(row);
                }
                self.table(
                    2,
                    rows,
                    "Postings made",
                    "Nothing has been posted yet.",
                    true,
                )?
            }
        };
        parts.push(section(
            "payroll-postings-list",
            "payroll-postings-heading",
            "Postings made",
            "",
            None,
            body,
        )?);
        if let Some(draft) = &self.settlement {
            parts.push(self.settlement_dialog(draft)?);
        }
        if self.reversing.is_some() && can_post {
            let reason = self
                .field(
                    "reversal",
                    "reason",
                    "payroll-reversal-reason",
                    "Reason",
                    &self.reversal,
                )
                .required()
                .attr("maxlength", "500");
            let date = self
                .field(
                    "reversal",
                    "entry_date",
                    "payroll-reversal-date",
                    "Entry date",
                    &self.reversal,
                )
                .hint("Leave blank for today.")
                .kind(InputKind::Date);
            // An irreversible write, confirmed as the shared confirmation
            // is (consequence first, Cancel beside the danger verb), with the
            // reason as its body. The verb submits the form, so what was just
            // typed always travels with it.
            parts.push(render(ReversalDialog {
                alert: self.dialog_alert("payroll-reversal-alert")?,
                fields: vec![render(reason)?, render(date)?],
            })?);
        }
        Ok(parts)
    }

    async fn source_parts(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        settled: &mut std::collections::HashSet<i64>,
    ) -> Result<Vec<Html>> {
        let payroll = self.pages.payroll.clone();
        let company = company(scope)?;
        let can_post = self.allowed(db, scope, POST_POSTINGS).await?;
        let can_settle = can_post
            && self.allowed(db, scope, bilibi_finance_ledger::VIEW).await?
            && self
                .allowed(db, scope, bilibi_finance_ledger::POST_ENTRIES)
                .await?;
        let mut parts = Vec::new();
        for (index, claims) in [false, true].into_iter().enumerate() {
            let (kind, title, empty) = if claims {
                ("claim", "Approved claims", "No approved claims.")
            } else {
                ("run", "Payroll runs", "No payroll runs yet.")
            };
            let result = if claims {
                payroll.list_claims(db, scope, company).await
            } else {
                payroll.list_payroll_runs(db, scope, company).await
            };
            let mut content = Html::EMPTY;
            let mut actions = Html::EMPTY;
            match result {
                Err(_) => content.push(&render(
                    EmptyState::forbidden(if claims {
                        "read the company's approved claims"
                    } else {
                        "read the company's payroll runs"
                    })
                    .id(format!("payroll-{kind}s-unavailable")),
                )?),
                Ok(sources) => {
                    if claims && can_post && sources.iter().any(|c| c["posting"].is_null()) {
                        actions = render(Button {
                            id: "payroll-post-all-claims",
                            event: "post_all_claims",
                            name: "id",
                            value: "0",
                            button_type: "button",
                            working: "Posting…",
                            body: Html::text("Post every unposted claim"),
                            ..Button::default()
                        })?;
                    }
                    let mut rows = Vec::new();
                    for source in sources {
                        let id = source["id"].as_i64().ok_or(Error::Internal)?;
                        let posting = &source["posting"];
                        let reversed = !posting["reversal"].is_null();
                        let posted = !posting.is_null();
                        let failure = source["last_failure"]["reason"].as_str();
                        let reference = source["reference"].as_str().unwrap_or("—").to_owned();
                        let mut cells = vec![
                            ("reference", reference.clone()),
                            (
                                "date",
                                bilibi_finance_ledger::dates::display_text(
                                    source[if claims { "approved_on" } else { "pay_date" }]
                                        .as_str()
                                        .unwrap_or(if claims {
                                            "unknown"
                                        } else {
                                            "missing or invalid"
                                        }),
                                ),
                            ),
                            ("failure", failure.unwrap_or("—").to_owned()),
                        ];
                        let settlement = &source["settlement"];
                        if claims {
                            cells.push((
                                "paid",
                                if source["reimbursed"] == true {
                                    source["paid_on"]
                                        .as_str()
                                        .map(bilibi_finance_ledger::dates::display_text)
                                        .unwrap_or_else(|| "Yes".into())
                                } else {
                                    "Not recorded".into()
                                },
                            ));
                            let amount = source["amount"]
                                .as_str()
                                .and_then(|v| v.parse::<Decimal>().ok())
                                // The recorded decimals, which are the claim
                                // currency's, not the book's.
                                .map(|v| bilibi_locale::money(v, v.scale()))
                                .unwrap_or_else(|| "—".into());
                            cells.push((
                                "amount",
                                format!(
                                    "{amount} {}",
                                    source["currency_code"].as_str().unwrap_or("")
                                ),
                            ));
                            cells.push((
                                "category",
                                source["category_code"].as_str().unwrap_or("—").to_owned(),
                            ));
                        } else {
                            cells.push(("status", "Approved".into()));
                        }
                        // In the books: the journal it posted (or that
                        // reversed it), linked; else whether it failed.
                        let standing = if !settlement.is_null() {
                            settled.insert(posting["id"].as_i64().ok_or(Error::Internal)?);
                            let mut html = if settlement["verified"] == true {
                                render(Badge::status(BadgeKind::Success, "Settled"))?
                            } else {
                                Html::text("Linked")
                            };
                            html.push(&Html::text(" "));
                            html.push(&EntryLink::html(
                                settlement["entry_id"].as_i64(),
                                settlement["entry_number"].as_i64(),
                            )?);
                            html
                        } else if posted {
                            let mut html = render(Badge::status(
                                if reversed {
                                    BadgeKind::Warning
                                } else {
                                    BadgeKind::Success
                                },
                                if reversed { "Reversed" } else { "Posted" },
                            ))?;
                            html.push(&Html::text(" "));
                            html.push(&EntryLink::html(
                                posting["entry_id"].as_i64(),
                                posting["entry_number"].as_i64(),
                            )?);
                            html
                        } else if failure.is_some() {
                            render(Badge::status(BadgeKind::Danger, "Failed"))?
                        } else {
                            render(Badge::status(BadgeKind::Neutral, "Not posted"))?
                        };
                        let mut row =
                            row(&format!("payroll-{kind}-{id}"), &cells).slot("standing", standing);
                        if can_post && !posted {
                            let what = if claims { "claim" } else { "run" };
                            row.actions.push(&if failure.is_some() {
                                icon_action(
                                    &format!("payroll-post-{kind}-{id}"),
                                    if claims { "post_claim" } else { "post_run" },
                                    id,
                                    "arrow-path",
                                    &format!("Retry posting {what} {reference}"),
                                )?
                            } else {
                                icon_action(
                                    &format!("payroll-post-{kind}-{id}"),
                                    if claims { "post_claim" } else { "post_run" },
                                    id,
                                    "document-check",
                                    &format!("Post {what} {reference}"),
                                )?
                            });
                        } else if can_settle
                            && posted
                            && !reversed
                            && settlement.is_null()
                            && source["reimbursed"] == true
                        {
                            row.actions.push(&render(Button {
                                id: &format!("payroll-settle-{id}"),
                                event: "settle",
                                name: "id",
                                value: &id.to_string(),
                                button_type: "button",
                                body: Html::text("Record settlement"),
                                ..Button::default()
                            })?);
                        } else if can_post && posted && !reversed && settlement.is_null() {
                            row.actions.push(&icon_action(
                                &format!("payroll-reverse-{kind}-{id}"),
                                "reverse",
                                posting["id"].as_i64().ok_or(Error::Internal)?,
                                "arrow-uturn-left",
                                &format!(
                                    "Reverse journal {}",
                                    posting["entry_number"].as_i64().unwrap_or_default()
                                ),
                            )?);
                        }
                        rows.push(row);
                    }
                    content.push(&self.table(index, rows, title, empty, true)?);
                }
            }
            let section_id = if claims {
                "payroll-claims"
            } else {
                "payroll-runs"
            };
            let heading_id = if claims {
                "payroll-claims-heading"
            } else {
                "payroll-runs-heading"
            };
            let mut body = render(SectionHeading {
                id: heading_id,
                title,
                class: "p-5 pb-0",
                actions,
                ..SectionHeading::default()
            })?;
            body.push(&content);
            parts.push(render(Card {
                id: section_id,
                class: "mt-6",
                inner_class: "p-0",
                role: "region",
                labelledby: heading_id,
                body,
                ..Card::default()
            })?);
        }
        Ok(parts)
    }
}

/// The reversal's confirmation: its reason and date, then Cancel and the
/// danger verb, which submits them.
#[derive(Template)]
#[template(
    source = r#"{% import "dialog.html" as dialog %}{% import "components.html" as ui %}{% call dialog::modal(id="payroll-reversal-modal", title="Reverse this posting", cancel_event="cancel_reversal", width=bilibi_ui::ModalWidth::Compact, description="This creates a journal with the debits and credits swapped.", role="alertdialog") %}{{ alert|safe }}<form id="payroll-reversal-form" data-change data-event="change_reversal" data-submit-event="confirm_reversal" class="mt-4 space-y-3">{% for field in fields %}{{ field|safe }}{% endfor %}<div class="mt-3 flex flex-wrap justify-end gap-2">{% call ui::button(id="payroll-reversal-modal-cancel", button_type="button", event="cancel_reversal") %}Cancel{% endcall %}{% call ui::button(id="payroll-reversal-modal-confirm", button_type="submit", variant=bilibi_ui::ButtonVariant::Danger, working="Reversing…") %}Reverse posting{% endcall %}</div></form>{% endcall %}"#,
    ext = "html"
)]
struct ReversalDialog {
    alert: Html,
    fields: Vec<Html>,
}

impl State {
    /// The postings page's live events: the reversal dialog opened, changed
    /// or confirmed, and a run or claim posted.
    pub(super) async fn posting_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        let payroll = self.pages.payroll.clone();
        match event {
            "settle" => self.open_settlement(db, scope, company, value).await?,
            "change_settlement" | "record_settlement" => {
                self.edit_settlement(
                    db,
                    scope,
                    credential,
                    company,
                    value,
                    event == "record_settlement",
                )
                .await?
            }
            "reverse" => {
                self.reversing = params::positive_id(value["id"].as_str());
                self.reversal.clear();
                self.errors.clear();
                self.dialog_alert = None;
                self.flash = None;
            }
            "change_reversal" | "confirm_reversal" => {
                // A submit carries the fields; an event without them confirms
                // the reason and date the page holds from typing.
                let posted = value
                    .as_object()
                    .is_some_and(|o| o.keys().any(|k| k.starts_with("reversal[")));
                if event == "change_reversal" || posted {
                    self.reversal = match read_form(value, "reversal", &["reason", "entry_date"]) {
                        Ok(form) => form,
                        Err(error) => {
                            self.refusal("reversal", error);
                            return Ok(());
                        }
                    };
                }
                if event == "confirm_reversal" {
                    self.errors.clear();
                    self.dialog_alert = None;
                    let Some(id) = self.reversing else {
                        return Ok(());
                    };
                    // The dialog is the confirmation: it names the reason the
                    // reversal is recorded with.
                    let written = match reversal(&self.reversal) {
                        Ok(r) => {
                            let mut input = serde_json::json!({
                                "company_id": company,
                                "posting_id": id,
                                "reason": r.reason,
                            });
                            if let Some(date) = r.entry_date {
                                input["entry_date"] = serde_json::json!(date.to_string());
                            }
                            self.pages
                                .write(
                                    db,
                                    scope,
                                    credential,
                                    "confirm_reversal",
                                    "finance.payroll.posting.reverse",
                                    input,
                                )
                                .await?
                        }
                        Err(e) => {
                            self.refusal("reversal", e);
                            return Ok(());
                        }
                    };
                    match written {
                        Written::Done(result) => {
                            let number = result["posting"]["reversal"]["entry_number"]
                                .as_i64()
                                .unwrap_or_default();
                            self.reversing = None;
                            self.reversal.clear();
                            self.flash = Some((
                                StatusKind::Success,
                                format!("Reversed as journal {number}."),
                            ));
                        }
                        other => self.written_refusal(
                            "reversal",
                            other,
                            &PayrollError::PostingNotFound.to_string(),
                        ),
                    }
                }
            }
            "post_run" | "post_claim" | "post_all_claims" => {
                // Resolve the source and standing again for every write.
                let id = params::positive_id(value["id"].as_str()).unwrap_or(0);
                if event == "post_all_claims" {
                    match payroll.list_claims(db, scope, company).await {
                        Ok(claims) => {
                            let ids = claims
                                .iter()
                                .filter(|c| c["posting"].is_null())
                                .filter_map(|c| c["id"].as_i64())
                                .collect::<Vec<_>>();
                            if ids.is_empty() && !self.allowed(db, scope, POST_POSTINGS).await? {
                                self.refusal("", PayrollError::Unauthorized);
                                return Ok(());
                            }
                            let mut posted = 0usize;
                            let mut failed = 0usize;
                            for claim_id in ids {
                                match self
                                    .pages
                                    .write(
                                        db,
                                        scope,
                                        credential,
                                        "post_all_claims",
                                        "finance.payroll.claim.post",
                                        serde_json::json!({
                                            "company_id": company,
                                            "claim_id": claim_id,
                                        }),
                                    )
                                    .await?
                                {
                                    Written::Done(_) => posted += 1,
                                    Written::Forbidden => {
                                        self.refusal("", PayrollError::Unauthorized);
                                        return Ok(());
                                    }
                                    _ => failed += 1,
                                }
                            }
                            self.flash = Some((
                                if failed == 0 {
                                    StatusKind::Success
                                } else {
                                    StatusKind::Error
                                },
                                format!("{posted} claims posted, {failed} failed."),
                            ));
                        }
                        Err(e) => self.refusal("", e),
                    }
                } else {
                    if id <= 0 {
                        if !self.allowed(db, scope, POST_POSTINGS).await? {
                            self.refusal("", PayrollError::Unauthorized);
                            return Ok(());
                        }
                        self.refusal(
                            "",
                            if !payroll.people_available() {
                                PayrollError::PeopleUnavailable
                            } else {
                                PayrollError::SourceNotFound
                            },
                        );
                        return Ok(());
                    }
                    let (contract, id_field, noun) = if event == "post_run" {
                        ("finance.payroll.run.post", "run_id", "Payroll run")
                    } else {
                        ("finance.payroll.claim.post", "claim_id", "Claim")
                    };
                    let written = self
                        .pages
                        .write(
                            db,
                            scope,
                            credential,
                            event,
                            contract,
                            serde_json::json!({"company_id": company, id_field: id}),
                        )
                        .await?;
                    match written {
                        Written::Done(result) => {
                            let number = result["posting"]["entry_number"]
                                .as_i64()
                                .unwrap_or_default();
                            self.flash = Some((
                                StatusKind::Success,
                                format!("{noun} posted as journal {number}."),
                            ));
                        }
                        other => self.written_refusal(
                            "",
                            other,
                            &PayrollError::SourceNotFound.to_string(),
                        ),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
