//! The Payroll settings page: the two accounts owed to staff chosen
//! in place (before setup the first waits for the second, so both save
//! together), the "+ Mapping" dialog, each mapping's accounts chosen in place
//! on its row, and the change history folded away.
use super::*;

impl State {
    /// One posting account chosen in place. Once set up, it is saved alone;
    /// before that it waits on the page until the other is chosen, then both
    /// are saved together, so nothing half-set is kept.
    pub(super) async fn save_account(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        value: &Value,
    ) -> Result<()> {
        let field = value["field"].as_str().ok_or(Error::Invalid)?;
        let label = SETTINGS_ACCOUNTS
            .iter()
            .find(|(key, _)| *key == field)
            .map(|(_, label)| *label)
            .ok_or(Error::Invalid)?;
        let key = inline_key(value);
        let submitted = value["value"]
            .as_str()
            .ok_or(Error::Invalid)?
            .trim()
            .to_owned();
        let Some(id) = params::positive_id(Some(&submitted)) else {
            self.statuses.put(
                key,
                CommitStatus::refusal(label, &submitted, &["choose an account"]),
            );
            return Ok(());
        };
        let payroll = self.pages.payroll.clone();
        let configured = match payroll.get_settings(db, scope, company).await {
            Ok(_) => true,
            Err(PayrollError::PayrollNotConfigured) => false,
            Err(e) => {
                self.statuses.put(key, CommitStatus::Error(e.to_string()));
                return Ok(());
            }
        };
        let mut input = serde_json::json!({"company_id": company});
        if configured {
            input[field] = serde_json::json!(id);
        } else {
            self.settings.insert(field.to_owned(), id.to_string());
            let held = |k: &str| self.settings.get(k).and_then(|v| v.parse::<i64>().ok());
            match (
                held("net_pay_account_id"),
                held("claims_payable_account_id"),
            ) {
                (Some(net), Some(claims)) => {
                    input["net_pay_account_id"] = serde_json::json!(net);
                    input["claims_payable_account_id"] = serde_json::json!(claims);
                }
                // The first choice waits on the page for the other.
                _ => {
                    self.statuses.put(key, CommitStatus::None);
                    return Ok(());
                }
            }
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "save_account",
                "finance.payroll.settings.set",
                input,
            )
            .await?
        {
            Written::Done(_) => {
                self.settings.clear();
                for (other, _) in SETTINGS_ACCOUNTS {
                    self.statuses
                        .put(format!("settings-{other}"), CommitStatus::None);
                }
                self.statuses.put(key, CommitStatus::Saved);
            }
            Written::Invalid { fields, rest } => {
                let mut matched = false;
                for (other, other_label) in SETTINGS_ACCOUNTS {
                    let reasons: Vec<&str> = fields
                        .iter()
                        .filter(|e| e.field == other)
                        .map(|e| e.message.as_str())
                        .collect();
                    if !reasons.is_empty() {
                        matched = true;
                        let shown = self.settings.get(other).cloned().unwrap_or_default();
                        let shown = if other == field {
                            submitted.clone()
                        } else {
                            shown
                        };
                        self.statuses.put(
                            format!("settings-{other}"),
                            CommitStatus::refusal(other_label, &shown, &reasons),
                        );
                    }
                }
                if !matched {
                    let message = if !rest.is_empty() {
                        rest.join("; ")
                    } else {
                        PayrollError::Invalid(fields).to_string()
                    };
                    self.statuses.put(key, CommitStatus::Error(message));
                }
            }
            Written::Forbidden => {
                self.statuses
                    .put(key, CommitStatus::Error(bilibi_ui::forbidden("do that")));
            }
            Written::NotFound => {
                self.statuses.put(
                    key,
                    CommitStatus::Error(PayrollError::CompanyNotFound.to_string()),
                );
            }
            Written::Refused(msg) => {
                self.statuses.put(key, CommitStatus::Error(msg));
            }
        }
        Ok(())
    }

    /// One value edited in place, keyed per row so each keeps its own
    /// outcome, and read-only for someone who cannot manage the setup.
    fn inline(
        &self,
        key: &str,
        field: &str,
        label: &str,
        value: String,
        id_value: String,
        can_manage: bool,
    ) -> InlineField {
        let mut inline = InlineField::new(format!("payroll-{key}"), field, label, value)
            .version(0)
            .status(self.statuses.get(key));
        inline.id_value = id_value;
        // A settings account saves alone; a mapping's, with its row's id.
        inline.save_event = if id_value_is_row(&inline.id_value) {
            "save_mapping_account"
        } else {
            "save_account"
        }
        .into();
        if !can_manage {
            inline = inline.readonly();
        }
        inline
    }

    /// An account chosen in place with the searchable combobox, the name
    /// first and the code muted.
    fn account_choice(
        &self,
        inline: InlineField,
        accounts: &[Account],
        current: Option<i64>,
        options: Vec<Choice>,
        can_manage: bool,
    ) -> Result<Html> {
        let display = match current {
            Some(id) => account_html(accounts, id)?,
            None if can_manage => Html::text("Choose an account"),
            None => Html::text("Not set"),
        };
        let editor = Combobox::new(format!("{}-input", inline.id), &inline.name)
            .aria_label(&inline.label)
            .placeholder("Search accounts")
            .wrapper_class("mb-0")
            .value(current.map(|id| id.to_string()).unwrap_or_default())
            .options(options);
        render(InlineChoice {
            field: inline,
            display,
            editor: render(editor)?,
        })
    }

    pub(super) async fn setup_parts(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<Vec<Html>> {
        let payroll = self.pages.payroll.clone();
        let company = company(scope)?;
        let settings = match payroll.get_settings(db, scope, company).await {
            Ok(s) => Some(s),
            Err(PayrollError::PayrollNotConfigured) => None,
            Err(_) => {
                return Ok(vec![render(
                    EmptyState::forbidden("view payroll posting accounts")
                        .id("payroll-setup-forbidden"),
                )?]);
            }
        };
        if settings.is_some() {
            self.settings.clear();
        }
        // Payroll-only readers still see their own records if Ledger is withheld.
        let accounts = payroll
            .ledger
            .list_accounts(db, scope, company)
            .await
            .unwrap_or_default();
        let can_manage = self.allowed(db, scope, MANAGE_SETTINGS).await?;
        let liability = account_choices(&accounts, true);
        let expense = account_choices(&accounts, false);
        let mut current = Html::default();
        if settings.is_none() {
            let mut alert_body = Html::text(if !can_manage {
                "Payroll posting is not set up yet. Someone who manages payroll posting must choose both accounts."
            } else if liability.is_empty() {
                "Payroll posting is not set up yet, and the chart has no active liability account to choose. Add one on the Chart of accounts."
            } else {
                "Payroll posting is not set up yet. Choose both accounts; they are saved together."
            });
            if can_manage && liability.is_empty() {
                alert_body.push(&Html::text(" "));
                alert_body.push(&render(bilibi_ui::ActionLink {
                    href: "/finance/ledger/accounts",
                    body: Html::text("Go to chart of accounts"),
                    ..bilibi_ui::ActionLink::default()
                })?);
            }
            current.push(&render(Alert {
                kind: StatusKind::Info,
                id: "payroll-settings-notice",
                class: "mb-3",
                body: alert_body,
            })?);
        }
        let mut items = Vec::new();
        for (field, label) in SETTINGS_ACCOUNTS {
            let saved = settings.as_ref().map(|s| {
                if field == "net_pay_account_id" {
                    s.net_pay_account_id
                } else {
                    s.claims_payable_account_id
                }
            });
            let held = self.settings.get(field).and_then(|v| v.parse::<i64>().ok());
            let value = held.or(saved);
            let key = format!("settings-{field}");
            let inline = self.inline(
                &key,
                field,
                label,
                value.map(|id| id.to_string()).unwrap_or_default(),
                String::new(),
                can_manage,
            );
            items.push(Fact {
                title: label,
                id: if field == "net_pay_account_id" {
                    "payroll-settings-net-pay"
                } else {
                    "payroll-settings-claims-payable"
                },
                value: self.account_choice(
                    inline,
                    &accounts,
                    value,
                    liability.clone(),
                    can_manage,
                )?,
            });
        }
        current.push(&render(Facts {
            id: "payroll-settings-current",
            items,
        })?);
        let mut parts = vec![section(
            "payroll-settings",
            "payroll-settings-heading",
            "Owed to staff",
            "Pay and claims not yet paid out are held in these accounts.",
            None,
            current,
        )?];
        let mappings = payroll
            .list_mappings(db, scope, company)
            .await
            .unwrap_or_default();
        let mut rows = Vec::new();
        for m in &mappings {
            let mut row = row(
                &format!("payroll-mapping-{}", m.id),
                &[
                    (
                        "kind",
                        if m.kind == "component" {
                            "Payroll component"
                        } else {
                            "Claim category"
                        }
                        .into(),
                    ),
                    ("code", m.code.clone()),
                    ("direction", direction_name(&m.direction).into()),
                ],
            );
            let (expense_needed, liability_needed) = needed(&m.direction);
            for (column, field, label, needed, current, options) in [
                (
                    "expense",
                    "expense_account_id",
                    "Expense account",
                    expense_needed,
                    m.expense_account_id,
                    &expense,
                ),
                (
                    "liability",
                    "liability_account_id",
                    "Liability account",
                    liability_needed,
                    m.liability_account_id,
                    &liability,
                ),
            ] {
                let cell = if needed {
                    let key = format!("mapping-{}-{field}", m.id);
                    let inline = self.inline(
                        &key,
                        field,
                        &format!("{label}, for {}", m.code),
                        current.map(|id| id.to_string()).unwrap_or_default(),
                        m.id.to_string(),
                        can_manage,
                    );
                    self.account_choice(inline, &accounts, current, options.clone(), can_manage)?
                } else {
                    Html::text("Not used")
                };
                row = row.slot(column, cell);
            }
            rows.push(row);
        }
        let table = self.table_with(
            0,
            rows,
            "Account mappings",
            EmptyState::missing(
                "No mappings yet",
                "A payroll run can be posted when every pay item in the run has an account.",
            )
            .id("payroll-mappings-empty")
            .action(if can_manage {
                render(CreateButton {
                    noun: "Mapping",
                    id: "payroll-mapping-new-empty",
                    event: "new_mapping",
                    button_type: "button",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            }),
            false,
        )?;
        parts.push(section(
            "payroll-mappings",
            "payroll-mappings-heading",
            "Account mappings",
            "Give each pay item and claim type an account.",
            Some(mappings.len()),
            table,
        )?);
        if can_manage && self.adding {
            parts.push(self.mapping_dialog(&expense, &liability)?);
        }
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
        let settings_changes = payroll
            .list_settings_changes(db, scope, company)
            .await
            .unwrap_or_default();
        let mapping_changes = payroll
            .list_mapping_changes(db, scope, company)
            .await
            .unwrap_or_default();
        let people = self
            .pages
            .people(
                db,
                scope,
                settings_changes
                    .iter()
                    .chain(&mapping_changes)
                    .flat_map(|c| {
                        [
                            c["changed_by_user_id"].as_i64(),
                            c["changed_by_impersonator_id"].as_i64(),
                        ]
                    }),
            )
            .await?;
        let mut timeline = Vec::with_capacity(settings_changes.len() + mapping_changes.len());
        for c in &settings_changes {
            if let Some(entry) = history_event(
                c,
                "payroll-settings-change",
                &accounts,
                &mappings,
                &people,
                true,
            ) {
                timeline.push(entry);
            }
        }
        for c in &mapping_changes {
            if let Some(entry) = history_event(
                c,
                "payroll-mapping-change",
                &accounts,
                &mappings,
                &people,
                false,
            ) {
                timeline.push(entry);
            }
        }
        timeline.sort_by_key(|(ts, id, _)| (std::cmp::Reverse(*ts), std::cmp::Reverse(*id)));
        let count = timeline.len();
        let events = timeline.into_iter().map(|(_, _, event)| event).collect();
        let history = render(
            bilibi_ui::history::History::new(
                "payroll-changes-history",
                "History",
                events,
                &display.timezone,
                display.mode.as_str(),
            )
            .empty(EmptyState::missing("No changes yet", "")),
        )?;
        let summary = match count {
            0 => "No changes yet".to_owned(),
            1 => "1 change".to_owned(),
            n => format!("{n} changes"),
        };
        parts.push(render(Card {
            id: "payroll-changes",
            class: "mt-6",
            body: render(Fold {
                id: "payroll-changes-fold",
                title: "History",
                summary: &summary,
                open: false,
                body: history,
            })?,
            ..Card::default()
        })?);
        Ok(parts)
    }
}

/// An account in a sentence ("Trade payables · 2000").
fn account_label(accounts: &[Account], id: Option<i64>) -> String {
    match id {
        None => "—".into(),
        Some(id) => accounts.iter().find(|a| a.id == id).map_or_else(
            || "Account unavailable".into(),
            |a| format!("{} · {}", a.name, a.code),
        ),
    }
}
/// An account as a cell shows it: the name, then the code muted.
fn account_html(accounts: &[Account], id: i64) -> Result<Html> {
    match accounts.iter().find(|a| a.id == id) {
        Some(a) => render(AccountName {
            name: &a.name,
            code: &a.code,
        }),
        None => Ok(Html::text("Account unavailable")),
    }
}
/// The accounts a choice may name, as the combobox lists them: the name
/// first, the code muted and searched alike.
fn account_choices(accounts: &[Account], liability: bool) -> Vec<Choice> {
    accounts
        .iter()
        .filter(|a| {
            a.postable()
                && if liability {
                    a.account_type == AccountType::Liability
                } else {
                    matches!(a.account_type, AccountType::Asset | AccountType::Expense)
                }
        })
        .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
        .collect()
}
fn parse_timestamp(value: &Value) -> Option<Timestamp> {
    let raw = value.as_str()?;
    raw.parse::<Timestamp>().ok().or_else(|| {
        raw.parse::<jiff::civil::DateTime>()
            .ok()?
            .to_zoned(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|z| z.timestamp())
    })
}

fn history_event(
    c: &Value,
    prefix: &str,
    accounts: &[Account],
    mappings: &[crate::Mapping],
    people: &People,
    settings: bool,
) -> Option<(Timestamp, i64, bilibi_ui::history::Event<'static>)> {
    use bilibi_ui::history::{Change, Circle, Event, Person};
    let at = parse_timestamp(&c["changed_at"])?;
    let id_num = c["id"].as_i64().unwrap_or(0);
    let mut changes = Vec::new();
    let mut push_change = |field: &str, old: &str, new: &str| {
        let from_id = c[old].as_i64();
        let to_id = c[new].as_i64();
        if from_id != to_id {
            changes.push(Change {
                field: field.to_owned(),
                from: account_label(accounts, from_id),
                to: account_label(accounts, to_id),
            });
        }
    };
    let (status, is_initial) = if settings {
        push_change(
            "Net pay",
            "old_net_pay_account_id",
            "new_net_pay_account_id",
        );
        push_change(
            "Claims payable",
            "old_claims_payable_account_id",
            "new_claims_payable_account_id",
        );
        let initial =
            c["old_net_pay_account_id"].is_null() && c["old_claims_payable_account_id"].is_null();
        (
            if initial {
                "Posting accounts set".to_owned()
            } else {
                "Posting accounts updated".to_owned()
            },
            initial,
        )
    } else {
        push_change(
            "Expense account",
            "old_expense_account_id",
            "new_expense_account_id",
        );
        push_change(
            "Liability account",
            "old_liability_account_id",
            "new_liability_account_id",
        );
        let initial =
            c["old_expense_account_id"].is_null() && c["old_liability_account_id"].is_null();
        let mapping = mappings
            .iter()
            .find(|m| Some(m.id) == c["mapping_id"].as_i64())
            .map_or_else(
                || "Removed mapping".to_owned(),
                |m| format!("{} ({})", m.code, direction_name(&m.direction)),
            );
        (
            if initial {
                format!("Mapping {mapping} added")
            } else {
                format!("Mapping {mapping} updated")
            },
            initial,
        )
    };
    let mut event = Event::new(format!("{prefix}-{id_num}"), at, status);
    event.circle = if is_initial {
        Circle::Created
    } else {
        Circle::Edit
    };
    event.person = Person::named(people.who(
        c["changed_by_user_id"].as_i64(),
        c["changed_by_impersonator_id"].as_i64(),
    ));
    event.changes = changes;
    event.comment = c["reason"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some((at, id_num, event))
}

/// Whether an in-place value belongs to a mapping row (its id) rather than
/// to the settings (no id).
fn id_value_is_row(id_value: &str) -> bool {
    !id_value.is_empty()
}

impl State {
    /// The settings page's live events: an account saved in place, the
    /// mapping dialog opened, changed or saved.
    pub(super) async fn setup_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        match event {
            "save_account" => {
                self.save_account(db, scope, credential, company, value)
                    .await?
            }
            "save_mapping_account" => {
                self.save_mapping_account(db, scope, credential, company, value)
                    .await?
            }
            "new_mapping" => {
                self.adding = true;
                self.mapping = default_mapping();
                self.errors.clear();
                self.dialog_alert = None;
                self.flash = None;
            }
            "change_mapping" | "save_mapping" => {
                self.mapping = match read_form(
                    value,
                    "mapping",
                    &[
                        "kind",
                        "code",
                        "direction",
                        "expense_account_id",
                        "liability_account_id",
                    ],
                ) {
                    Ok(form) => form,
                    Err(error) => {
                        self.refusal("mapping", error);
                        return Ok(());
                    }
                };
                reconcile_mapping(&mut self.mapping);
                if event == "save_mapping" {
                    self.errors.clear();
                    self.dialog_alert = None;
                    let written = match (
                        account_id(&self.mapping, "expense_account_id", false),
                        account_id(&self.mapping, "liability_account_id", false),
                    ) {
                        (Ok(expense), Ok(liability)) => {
                            let mut input = serde_json::json!({
                                "company_id": company,
                                "kind": get(&self.mapping, "kind"),
                                "code": get(&self.mapping, "code"),
                                "direction": get(&self.mapping, "direction"),
                            });
                            if let Some(id) = expense {
                                input["expense_account_id"] = serde_json::json!(id);
                            }
                            if let Some(id) = liability {
                                input["liability_account_id"] = serde_json::json!(id);
                            }
                            self.pages
                                .write(
                                    db,
                                    scope,
                                    credential,
                                    "save_mapping",
                                    "finance.payroll.mapping.save",
                                    input,
                                )
                                .await?
                        }
                        (Err(e), _) | (_, Err(e)) => {
                            self.refusal("mapping", e);
                            return Ok(());
                        }
                    };
                    match written {
                        Written::Done(result) => {
                            let code = result["mapping"]["code"].as_str().unwrap_or_default();
                            let direction =
                                result["mapping"]["direction"].as_str().unwrap_or_default();
                            self.flash = Some((
                                StatusKind::Success,
                                format!("Mapping {code} ({}) saved.", direction_name(direction)),
                            ));
                            self.mapping = default_mapping();
                            self.adding = false;
                        }
                        other => self.written_refusal(
                            "mapping",
                            other,
                            "This mapping is no longer here.",
                        ),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
