//! New account and new account group modals on Chart of accounts.
use super::*;

/// The new-account dialog's values and what the ledger said about them.
#[derive(Default)]
pub(super) struct Draft {
    code: String,
    name: String,
    account_type: String,
    parent: String,
    retained: bool,
    pub(super) refusal: Refusal,
    pub(super) notice: String,
}

impl Draft {
    pub(super) fn new() -> Self {
        Self {
            account_type: "asset".into(),
            ..Self::default()
        }
    }

    pub(super) fn read(&mut self, value: &Value) -> bilibi_database::Result<()> {
        let fields = params::form_values_checked(value, "account", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        self.code = fields.get("code").cloned().unwrap_or_default();
        self.name = fields.get("name").cloned().unwrap_or_default();
        self.account_type = fields.get("account_type").cloned().unwrap_or_default();
        self.parent = fields.get("parent").cloned().unwrap_or_default();
        self.retained = fields.get("retained").map(String::as_str) == Some("true");
        Ok(())
    }

    fn equity(&self) -> bool {
        self.account_type == "equity"
    }

    /// Whether `account` can hold an account of the chosen type: an account
    /// group of the same type, as the ledger requires.
    fn can_group(&self, account: &view::Account) -> bool {
        account.is_group && account.account_type == self.account_type
    }

    /// Drops what the chosen type no longer allows, after the person changed
    /// it: a group of another type, and the retained-earnings designation on
    /// anything but an equity account. The ledger's own check still decides.
    pub(super) fn reconcile(&mut self, chart: &[view::Account]) {
        if !self.equity() {
            self.retained = false;
        }
        let eligible = self
            .parent
            .parse::<i64>()
            .ok()
            .and_then(|id| chart.iter().find(|a| a.id == id))
            .is_some_and(|parent| self.can_group(parent));
        if !eligible {
            self.parent.clear();
        }
    }

    fn input(&self) -> Value {
        let mut input = json!({
            "code": self.code.trim(),
            "name": self.name.trim(),
            "account_type": self.account_type,
        });
        if let Ok(parent) = self.parent.parse::<i64>() {
            input["parent_id"] = json!(parent);
        }
        // A designation ticked while the type was equity never travels with
        // another type.
        if self.retained && self.equity() {
            input["retained_earnings"] = json!(true);
        }
        input
    }
}

/// The new-group dialog's values and what the ledger said about them.
#[derive(Default)]
pub(super) struct GroupDraft {
    code: String,
    name: String,
    account_type: String,
    parent: String,
    refusal: Refusal,
    notice: String,
}

impl GroupDraft {
    pub(super) fn new() -> Self {
        Self {
            account_type: "asset".into(),
            ..Self::default()
        }
    }

    fn read(&mut self, value: &Value) -> bilibi_database::Result<()> {
        let fields = params::form_values_checked(value, "group", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        self.code = fields.get("code").cloned().unwrap_or_default();
        self.name = fields.get("name").cloned().unwrap_or_default();
        self.account_type = fields.get("account_type").cloned().unwrap_or_default();
        self.parent = fields.get("parent").cloned().unwrap_or_default();
        Ok(())
    }

    /// Drops a group of another type once the type changes; the ledger's own
    /// check still decides.
    fn reconcile(&mut self, chart: &[view::Account]) {
        let eligible = self
            .parent
            .parse::<i64>()
            .ok()
            .and_then(|id| chart.iter().find(|a| a.id == id))
            .is_some_and(|parent| parent.is_group && parent.account_type == self.account_type);
        if !eligible {
            self.parent.clear();
        }
    }

    fn input(&self) -> Value {
        let mut input = json!({
            "code": self.code.trim(),
            "name": self.name.trim(),
            "account_type": self.account_type,
        });
        if let Ok(parent) = self.parent.parse::<i64>() {
            input["parent_id"] = json!(parent);
        }
        input
    }
}

impl Accounts {
    pub(super) fn form(&self, chart: &[view::Account]) -> Result<Html> {
        let draft = self.draft.as_ref().ok_or(Error::Internal)?;
        let type_word = view::type_label(&draft.account_type).to_lowercase();
        // Only an account group of the same type can hold the new account.
        let eligible = view::by_name(chart.iter().filter(|a| draft.can_group(a)));
        let mut parents = vec![Choice::new("No group", "")];
        parents.extend(eligible.iter().map(|a| view::account_choice(a)));
        let parent_hint = if eligible.is_empty() {
            format!("Optional. This company has no {type_word} account group yet.")
        } else {
            format!("Optional. An account group of the same type ({type_word}).")
        };
        // Designating a new account releases the account that holds retained
        // earnings now, so the dialog says which one before the person ticks it.
        let retained_hint = if !draft.equity() {
            "Only an equity account can hold retained earnings.".to_owned()
        } else {
            match chart.iter().find(|a| a.retained_earnings) {
                Some(holder) => format!(
                    "The year-end close posts profit or loss here. This replaces {}, which holds retained earnings now.",
                    view::account_label(holder)
                ),
                None => "The year-end close posts profit or loss here.".to_owned(),
            }
        };
        let errors = |name: &str| {
            draft
                .refusal
                .field(name)
                .iter()
                .map(|m| error_text(name, m))
                .collect::<Vec<_>>()
        };
        let field = |key: &str, label: &str, value: &str| {
            Field::in_form("account", key)
                .id(format!("ledger-account-{key}"))
                .label(label)
                .value(value)
                .errors(errors(key))
                .attr("data-debounce", "300")
        };
        let mut body = Html::EMPTY;
        if !draft.notice.is_empty() {
            body.push(&render(Alert {
                id: "ledger-account-notice",
                kind: StatusKind::Error,
                body: Html::text(&draft.notice),
                ..Alert::default()
            })?);
        }
        let base = draft.refusal.alert(&[
            "code",
            "name",
            "account_type",
            "parent_id",
            "retained_earnings",
        ]);
        if !base.is_empty() {
            body.push(&render(Alert {
                id: "ledger-account-base",
                kind: StatusKind::Error,
                body: Html::text(&base.join(" ")),
                ..Alert::default()
            })?);
        }
        for f in [
            field("code", "Code", &draft.code)
                .required()
                .hint("Up to 50 characters (cannot be changed later)."),
            field("name", "Name", &draft.name).required(),
            field("account_type", "Type", &draft.account_type)
                .kind(InputKind::Select)
                .options(
                    AccountType::ALL
                        .iter()
                        .map(|t| Choice::new(view::type_label(t.as_str()), t.as_str()))
                        .collect(),
                )
                .hint("The type cannot be changed later."),
        ] {
            body.push(&render(f)?);
        }
        let parent = field("parent", "Group under", &draft.parent);
        body.push(&render(
            Combobox::new(parent.id.clone(), parent.name.clone())
                .label("Group under")
                .placeholder("No group")
                .value(&draft.parent)
                .options(parents)
                .errors(errors("parent_id"))
                .hint(parent_hint),
        )?);
        let mut retained = field("retained", "Use for retained earnings", "true")
            .errors(errors("retained_earnings"))
            .kind(InputKind::Checkbox)
            .checked(draft.retained && draft.equity())
            .hint(retained_hint);
        if !draft.equity() {
            // Greyed, with the line above saying what unlocks it; a disabled
            // box posts nothing, so no designation rides along.
            retained = retained.disabled();
        }
        body.push(&render(retained)?);
        let actions = {
            let mut a = render(Button {
                id: "ledger-account-cancel",
                button_type: "button",
                event: "close_modal",
                body: Html::text("Cancel"),
                ..Button::default()
            })?;
            a.push(&render(Button {
                id: "ledger-account-create",
                button_type: "button",
                event: "create",
                variant: ButtonVariant::Primary,
                working: "Adding…",
                body: Html::text("Add account"),
                ..Button::default()
            })?);
            a
        };
        render(Form {
            id: "ledger-account-form",
            event: "validate",
            change: true,
            class: "mt-4",
            body,
            actions: dialog_actions(actions)?,
        })
    }

    pub(super) async fn create(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(company) = self.target(db, scope).await? else {
            self.flash.error("Select one company you can work in.");
            return Ok(());
        };
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        match self
            .pages
            .submit_in(
                db,
                scope,
                company,
                credential,
                "create",
                "finance.ledger.account.create",
                draft.input(),
            )
            .await?
        {
            Ok(done) => {
                let code = done["result"]["record"]["code"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                self.draft = None;
                self.flash.success(format!("Account {code} added."));
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                draft.notice.clear();
            }
            Err(failure) => {
                draft.notice = failure.text("The account");
            }
        }
        Ok(())
    }

    pub(super) fn group_dialog(
        &mut self,
        chart: &[view::Account],
        company_name: &str,
        editable: bool,
    ) -> Result<Html> {
        if let Some(draft) = &mut self.group_draft {
            draft.reconcile(chart);
        }
        if self.group_draft.is_none() || !editable {
            return Ok(Html::EMPTY);
        }
        let form = self.group_form(chart)?;
        render(Modal {
            id: "ledger-group-modal",
            title: "New account group",
            description: &format!("Add an account group to {company_name}."),
            cancel_event: "close_group_modal",
            body: form,
            ..Modal::default()
        })
    }

    fn group_form(&self, chart: &[view::Account]) -> Result<Html> {
        let draft = self.group_draft.as_ref().ok_or(Error::Internal)?;
        let type_word = view::type_label(&draft.account_type).to_lowercase();
        let eligible = view::by_name(
            chart
                .iter()
                .filter(|a| a.is_group && a.account_type == draft.account_type),
        );
        let mut parents = vec![Choice::new("No group", "")];
        parents.extend(eligible.iter().map(|a| view::account_choice(a)));
        let parent_hint = if eligible.is_empty() {
            format!("Optional. This company has no {type_word} group to put it in yet.")
        } else {
            format!("Optional. Another group of the same type ({type_word}).")
        };
        let errors = |name: &str| {
            draft
                .refusal
                .field(name)
                .iter()
                .map(|m| error_text(name, m))
                .collect::<Vec<_>>()
        };
        let field = |key: &str, label: &str, value: &str| {
            Field::in_form("group", key)
                .id(format!("ledger-group-{key}"))
                .label(label)
                .value(value)
                .errors(errors(key))
                .attr("data-debounce", "300")
        };
        let mut body = Html::EMPTY;
        if !draft.notice.is_empty() {
            body.push(&render(Alert {
                id: "ledger-group-notice",
                kind: StatusKind::Error,
                body: Html::text(&draft.notice),
                ..Alert::default()
            })?);
        }
        let base = draft
            .refusal
            .alert(&["code", "name", "account_type", "parent_id"]);
        if !base.is_empty() {
            body.push(&render(Alert {
                id: "ledger-group-base",
                kind: StatusKind::Error,
                body: Html::text(&base.join(" ")),
                ..Alert::default()
            })?);
        }
        for f in [
            field("code", "Code", &draft.code)
                .required()
                .hint("Up to 50 characters (cannot be changed later)."),
            field("name", "Name", &draft.name).required(),
            field("account_type", "Type", &draft.account_type)
                .kind(InputKind::Select)
                .options(
                    AccountType::ALL
                        .iter()
                        .map(|t| Choice::new(view::type_label(t.as_str()), t.as_str()))
                        .collect(),
                )
                .hint("Cannot be changed later, and groups take no postings."),
        ] {
            body.push(&render(f)?);
        }
        let parent = field("parent", "Group under", &draft.parent);
        body.push(&render(
            Combobox::new(parent.id.clone(), parent.name.clone())
                .label("Group under")
                .placeholder("No group")
                .value(&draft.parent)
                .options(parents)
                .errors(errors("parent_id"))
                .hint(parent_hint),
        )?);
        let actions = {
            let mut a = render(Button {
                id: "ledger-group-cancel",
                button_type: "button",
                event: "close_group_modal",
                body: Html::text("Cancel"),
                ..Button::default()
            })?;
            a.push(&render(Button {
                id: "ledger-group-create",
                button_type: "button",
                event: "create_group",
                variant: ButtonVariant::Primary,
                working: "Adding…",
                body: Html::text("Add group"),
                ..Button::default()
            })?);
            a
        };
        render(Form {
            id: "ledger-group-form",
            event: "validate_group",
            change: true,
            class: "mt-4",
            body,
            actions: dialog_actions(actions)?,
        })
    }

    pub(super) async fn group_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        match event {
            "new_group" => {
                if self
                    .pages
                    .allowed(db, scope, capability_for("create_account"))
                    .await?
                {
                    self.draft = None;
                    self.group_draft = Some(GroupDraft::new());
                }
            }
            "close_group_modal" => self.group_draft = None,
            "validate_group" => {
                if let Some(draft) = &mut self.group_draft {
                    draft.read(value)?;
                    draft.refusal = Refusal::default();
                    draft.notice.clear();
                }
            }
            "create_group" => {
                let Some(company) = self.target(db, scope).await? else {
                    self.flash.error("Select one company you can work in.");
                    return Ok(());
                };
                let Some(draft) = &mut self.group_draft else {
                    return Ok(());
                };
                match self
                    .pages
                    .submit_in(
                        db,
                        scope,
                        company,
                        credential,
                        "create_group",
                        "finance.ledger.account_group.create",
                        draft.input(),
                    )
                    .await?
                {
                    Ok(done) => {
                        let code = done["result"]["record"]["code"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        self.group_draft = None;
                        self.flash.success(format!("Group {code} added."));
                    }
                    Err(Failure::Refused(refusal)) => {
                        draft.refusal = refusal;
                        draft.notice.clear();
                    }
                    Err(failure) => {
                        draft.notice = failure.text("The group");
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
}
