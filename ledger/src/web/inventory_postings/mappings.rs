//! Account mappings tab, inline combobox editors, create dialog and change
//! history for `/finance/ledger/inventory?tab=mappings`.
use super::{load_more_bar, role_pair_label, InventoryPage, MappingDraft, RemoveConfirm};
use crate::inventory_accounting::{InventoryAccountRole, InventoryCounterpartRole};
use crate::web::{dialog_actions, error_text, instant, render, view, Failure, Refusal, DENIED};
use crate::{AccountName, MANAGE_ACCOUNTS};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, Badge, BadgeKind, Button, ButtonVariant, Card, Cell, Choice, Combobox,
    CommitStatus, Field, FlexRow, FlexTable, Fold, Form, Html, IconButton, IconKind, InlineChoice,
    InlineField, InputKind, Modal, StatusKind, TableEmpty,
};
use serde_json::{json, Value};

fn asset_choices(accounts: &[view::Account]) -> Vec<Choice> {
    let mut choices = vec![Choice::new("Choose an asset account", "")];
    choices.extend(
        view::by_name(
            accounts
                .iter()
                .filter(|a| a.active && !a.is_group && a.account_type == "asset"),
        )
        .into_iter()
        .map(view::account_choice),
    );
    choices
}

fn all_choices(accounts: &[view::Account]) -> Vec<Choice> {
    let mut choices = vec![Choice::new("Choose an account", "")];
    choices.extend(
        view::by_name(accounts.iter().filter(|a| a.active && !a.is_group))
            .into_iter()
            .map(view::account_choice),
    );
    choices
}

fn account_inline(
    key: &str,
    field: &str,
    label: &str,
    current_id: i64,
    display_label: &str,
    mapping_id: i64,
    choices: Vec<Choice>,
    can_manage: bool,
    status: CommitStatus,
) -> Result<Html> {
    let mut inline = InlineField::new(
        format!("inventory-{key}"),
        field,
        label,
        current_id.to_string(),
    )
    .version(0)
    .status(status);
    inline.id_value = mapping_id.to_string();
    inline.save_event = "inline_mapping".into();
    if !can_manage {
        inline = inline.readonly();
    }
    let display = AccountName::label(display_label)?;
    let editor = Combobox::new(format!("inventory-{key}-input"), inline.name.clone())
        .aria_label(label)
        .placeholder("Choose an account")
        .wrapper_class("mb-0")
        .value(current_id.to_string())
        .options(choices);
    render(InlineChoice {
        field: inline,
        display,
        editor: render(editor)?,
    })
}

pub(super) fn mapping_modal(
    company_name: &str,
    accounts: &[view::Account],
    draft: &MappingDraft,
) -> Result<Html> {
    let errors = |name: &str| -> Vec<String> {
        draft
            .refusal
            .field(name)
            .into_iter()
            .map(|m| error_text(name, &m))
            .collect()
    };
    let mut body = Html::EMPTY;
    let mut messages = draft.refusal.alert(&[
        "account_role",
        "counterpart_role",
        "inventory_account_id",
        "counterpart_account_id",
        "reason",
    ]);
    if !draft.notice.is_empty() {
        messages.push(draft.notice.clone());
    }
    if !messages.is_empty() {
        body.push(&render(Alert {
            id: "inventory-mapping-refusal",
            kind: StatusKind::Error,
            class: "mb-3",
            body: Html::text(&messages.join(" ")),
        })?);
    }

    let role_opts: Vec<Choice> = InventoryAccountRole::ALL
        .iter()
        .map(|r| Choice::new(r.label(), r.as_str()))
        .collect();
    let cp_opts: Vec<Choice> = InventoryCounterpartRole::ALL
        .iter()
        .map(|r| Choice::new(r.label(), r.as_str()))
        .collect();

    body.push(&render(
        Field::in_form("mapping", "account_role")
            .id("inventory-map-account-role")
            .label("Inventory role")
            .kind(InputKind::Select)
            .value(&draft.account_role)
            .required()
            .options(role_opts)
            .errors(errors("account_role")),
    )?);
    body.push(&render(
        Field::in_form("mapping", "counterpart_role")
            .id("inventory-map-counterpart-role")
            .label("Counterpart role")
            .kind(InputKind::Select)
            .value(&draft.counterpart_role)
            .required()
            .options(cp_opts)
            .errors(errors("counterpart_role")),
    )?);
    body.push(&render(
        Combobox::new("inventory-map-inv-account", "mapping[inventory_account_id]")
            .label("Inventory account *")
            .aria_label("Inventory account")
            .placeholder("Choose an asset account")
            .value(&draft.inventory_account_id)
            .options(asset_choices(accounts))
            .hint("Active non-group Asset account (Raw Material, WIP, or Finished Goods).")
            .errors(errors("inventory_account_id")),
    )?);
    body.push(&render(
        Combobox::new(
            "inventory-map-cp-account",
            "mapping[counterpart_account_id]",
        )
        .label("Counterpart account *")
        .aria_label("Counterpart account")
        .placeholder("Choose a counterpart account")
        .value(&draft.counterpart_account_id)
        .options(all_choices(accounts))
        .hint("Offsetting GL account (GRNI, WIP, COGS, Variance, or Inventory transfer).")
        .errors(errors("counterpart_account_id")),
    )?);
    body.push(&render(
        Field::in_form("mapping", "reason")
            .id("inventory-map-reason")
            .label("Reason")
            .value(&draft.reason)
            .hint("Optional audit note (up to 500 characters).")
            .errors(errors("reason"))
            .attr("maxlength", "500")
            .attr("data-debounce", "300"),
    )?);

    let mut actions = render(Button {
        id: "inventory-mapping-cancel",
        button_type: "button",
        event: "close_mapping",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    actions.push(&render(Button {
        id: "inventory-mapping-save",
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working: "Saving…",
        body: Html::text("Save mapping"),
        ..Button::default()
    })?);

    let form = Form {
        id: "inventory-mapping-form",
        event: "validate_mapping",
        change: true,
        class: "mt-4",
        body,
        actions: dialog_actions(actions)?,
    }
    .submit_event("save_mapping")
    .map_err(|_| Error::Internal)?;

    render(Modal {
        id: "inventory-mapping-modal",
        title: "Set inventory role mapping",
        description: &format!("{company_name}. Maps a Factory inventory role pair to GL accounts."),
        cancel_event: "close_mapping",
        body: form,
        ..Modal::default()
    })
}

impl InventoryPage {
    pub(super) async fn render_mappings_tab(
        &mut self,
        db: &Db,
        scope: &Scope,
        can_manage: bool,
    ) -> Result<(Html, usize)> {
        let mut content = Html::EMPTY;
        if can_manage && !self.summary.unmapped_pairs.is_empty() {
            let mut body = Html::text("Unmapped role pairs with held events: ");
            for (idx, pair) in self.summary.unmapped_pairs.iter().enumerate() {
                if idx > 0 {
                    body.push(&Html::text(" "));
                }
                let pair_val = format!("{}:{}", pair.account_role, pair.counterpart_role);
                body.push(&render(Button {
                    id: &format!("inventory-quick-map-{idx}"),
                    button_type: "button",
                    event: "open_mapping",
                    name: "pair",
                    value: &pair_val,
                    class: "mr-1 mt-1",
                    body: Html::text(&format!(
                        "Map {}",
                        role_pair_label(&pair.account_role, &pair.counterpart_role)
                    )),
                    ..Button::default()
                })?);
            }
            content.push(&render(Alert {
                id: "inventory-unmapped-quick-actions",
                kind: StatusKind::Info,
                class: "mb-3",
                body,
            })?);
        }

        let inv_choices = asset_choices(&self.accounts);
        let cp_choices = all_choices(&self.accounts);
        self.mapping_columns
            .load(&self.mappings, |m| m.id.to_string());
        let mut rows = Vec::new();
        for m in &self.mappings {
            let inv_label = format!(
                "{} · {}",
                m.inventory_account_name, m.inventory_account_code
            );
            let cp_label = format!(
                "{} · {}",
                m.counterpart_account_name, m.counterpart_account_code
            );
            let mut row = FlexRow::new(m.id.to_string())
                .cell(
                    "account_role",
                    Cell::text(
                        InventoryAccountRole::parse(&m.account_role)
                            .map_or(m.account_role.as_str(), |r| r.label()),
                    ),
                )
                .cell(
                    "counterpart_role",
                    Cell::text(
                        InventoryCounterpartRole::parse(&m.counterpart_role)
                            .map_or(m.counterpart_role.as_str(), |r| r.label()),
                    ),
                )
                .slot(
                    "inventory_account",
                    account_inline(
                        &format!("map-{}-inv", m.id),
                        "inventory_account_id",
                        "Inventory account",
                        m.inventory_account_id,
                        &inv_label,
                        m.id,
                        inv_choices.clone(),
                        can_manage,
                        self.statuses.get(&format!("map-{}-inv", m.id)),
                    )?,
                )
                .slot(
                    "counterpart_account",
                    account_inline(
                        &format!("map-{}-cp", m.id),
                        "counterpart_account_id",
                        "Counterpart account",
                        m.counterpart_account_id,
                        &cp_label,
                        m.id,
                        cp_choices.clone(),
                        can_manage,
                        self.statuses.get(&format!("map-{}-cp", m.id)),
                    )?,
                );
            if can_manage {
                let mut row_actions = Html::EMPTY;
                row_actions.push(&render(IconButton {
                    kind: IconKind::Danger,
                    id: &format!("inventory-remove-mapping-{}", m.id),
                    button_type: "button",
                    event: "ask_remove",
                    name: "mapping_id",
                    value: &m.id.to_string(),
                    ..IconButton::new("trash", "Remove mapping")
                })?);
                row.actions = row_actions;
            }
            rows.push(row);
        }
        let count = rows.len();
        let actions = rows.iter().any(|row| !row.actions.is_empty());
        let mut table = FlexTable::new(
            &self.mapping_columns.id,
            self.mapping_columns.flex_columns(),
            rows,
        );
        table.actions = actions;
        table.caption = "Inventory GL account mappings";
        table.zoom = self.mapping_columns.zoom;
        table.suggestions = self.mapping_columns.flex_suggestions();
        table.add_query = &self.mapping_columns.add_query;
        table.empty = Some(TableEmpty::Content(Html::text(
            "No inventory role mappings are configured yet.",
        )));
        content.push(&render(Card {
            id: "ledger-inventory-mappings-card",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })?);

        content.push(&self.render_history_fold(db, scope).await?);
        Ok((content, count))
    }

    async fn render_history_fold(&mut self, db: &Db, scope: &Scope) -> Result<Html> {
        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                self.mapping_changes
                    .iter()
                    .flat_map(|c| [Some(c.changed_by_user_id), c.changed_by_impersonator_id]),
            )
            .await?;
        let account_name = |id: Option<i64>| -> String {
            match id {
                Some(id) => self
                    .accounts
                    .iter()
                    .find(|a| a.id == id)
                    .map_or_else(|| format!("Account #{id}"), view::account_label),
                None => "—".into(),
            }
        };
        self.history_columns
            .load(&self.mapping_changes, |c| c.id.to_string());
        let mut rows = Vec::new();
        for c in &self.mapping_changes {
            let badge = match c.action.as_str() {
                "created" => Badge::status(BadgeKind::Success, "Created"),
                "removed" => Badge::status(BadgeKind::Warning, "Removed"),
                _ => Badge::status(BadgeKind::Neutral, "Updated"),
            };
            let accounts_summary = format!(
                "Inv: {} | Counterpart: {}",
                account_name(c.new_inventory_account_id.or(c.old_inventory_account_id)),
                account_name(
                    c.new_counterpart_account_id
                        .or(c.old_counterpart_account_id)
                ),
            );
            rows.push(
                FlexRow::new(c.id.to_string())
                    .slot("action", render(badge)?)
                    .cell(
                        "roles",
                        Cell::text(role_pair_label(&c.account_role, &c.counterpart_role)),
                    )
                    .cell("accounts", Cell::text(accounts_summary))
                    .cell("reason", Cell::text(c.reason.as_deref().unwrap_or("—")))
                    .cell(
                        "who",
                        Cell::text(
                            people.who(Some(c.changed_by_user_id), c.changed_by_impersonator_id),
                        ),
                    )
                    .slot(
                        "when",
                        instant(&display, &c.changed_at, &format!("map-hist-{}", c.id))?,
                    ),
            );
        }
        let summary = match self.mapping_changes.len() {
            0 => "No mapping changes yet".to_owned(),
            1 => "1 change".to_owned(),
            n => format!("{n} changes"),
        };
        let mut table = FlexTable::new(
            &self.history_columns.id,
            self.history_columns.flex_columns(),
            rows,
        );
        table.caption = "Inventory mapping change history";
        table.event = "history_grid";
        table.framed = true;
        table.zoom = self.history_columns.zoom;
        table.suggestions = self.history_columns.flex_suggestions();
        table.add_query = &self.history_columns.add_query;
        table.empty = Some(TableEmpty::Content(Html::text("No mapping changes yet.")));
        let mut fold_body = render(table)?;
        if self.history_next.is_some() {
            fold_body.push(&load_more_bar(
                "ledger-inventory-history-more",
                Some("history"),
                false,
            )?);
        }
        let mut wrap = Html::EMPTY;
        wrap.push(&render(Fold {
            id: "ledger-inventory-mapping-history-fold",
            title: "Mapping change history",
            summary: &summary,
            open: self.history_open,
            body: fold_body,
        })?);
        Ok(wrap)
    }

    pub(super) async fn open_mapping_dialog(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        prefill_account_role: Option<&str>,
        prefill_counterpart_role: Option<&str>,
    ) -> Result<()> {
        if !self.pages.allowed(db, scope, MANAGE_ACCOUNTS).await? {
            self.flash.error(DENIED);
            return Ok(());
        }
        let (acc_role, cp_role) = match (prefill_account_role, prefill_counterpart_role) {
            (Some(a), Some(c)) if !a.is_empty() && !c.is_empty() => (a.to_owned(), c.to_owned()),
            _ => match self.summary.unmapped_pairs.first() {
                Some(p) => (p.account_role.clone(), p.counterpart_role.clone()),
                None => (
                    InventoryAccountRole::RawMaterial.as_str().into(),
                    InventoryCounterpartRole::GoodsReceivedNotInvoiced
                        .as_str()
                        .into(),
                ),
            },
        };
        self.mapping_draft = Some(MappingDraft {
            account_role: acc_role,
            counterpart_role: cp_role,
            ..MappingDraft::default()
        });
        Ok(())
    }

    pub(super) fn validate_mapping(&mut self, value: &Value) -> Result<()> {
        let Some(draft) = &mut self.mapping_draft else {
            return Ok(());
        };
        let fields = params::form_values_checked(value, "mapping", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        draft.account_role = fields.get("account_role").cloned().unwrap_or_default();
        draft.counterpart_role = fields.get("counterpart_role").cloned().unwrap_or_default();
        draft.inventory_account_id = fields
            .get("inventory_account_id")
            .cloned()
            .unwrap_or_default();
        draft.counterpart_account_id = fields
            .get("counterpart_account_id")
            .cloned()
            .unwrap_or_default();
        draft.reason = fields.get("reason").cloned().unwrap_or_default();
        draft.refusal = Refusal::default();
        draft.notice.clear();
        Ok(())
    }

    pub(super) async fn save_mapping(
        &mut self,
        r: &mut bilibi_ui::page::LiveRequest<'_, Scope>,
    ) -> Result<()> {
        if !self.pages.allowed(r.db, r.scope, MANAGE_ACCOUNTS).await? {
            self.flash.error(DENIED);
            self.mapping_draft = None;
            return Ok(());
        }
        let Some(draft) = &mut self.mapping_draft else {
            return Ok(());
        };
        let mut input = json!({
            "account_role": draft.account_role,
            "counterpart_role": draft.counterpart_role,
            "inventory_account_id": draft.inventory_account_id.parse::<i64>().unwrap_or(0),
            "counterpart_account_id": draft.counterpart_account_id.parse::<i64>().unwrap_or(0),
        });
        if !draft.reason.trim().is_empty() {
            input["reason"] = json!(draft.reason.trim());
        }
        match self
            .pages
            .submit(
                r.db,
                r.scope,
                r.credential,
                "save_mapping",
                "finance.ledger.inventory.mapping.set",
                input,
            )
            .await?
        {
            Ok(_) => {
                let label = role_pair_label(&draft.account_role, &draft.counterpart_role);
                self.mapping_draft = None;
                self.flash
                    .success(format!("Saved account mapping for {label}."));
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                draft.notice.clear();
            }
            Err(failure) => draft.notice = failure.text("The mapping"),
        }
        Ok(())
    }

    pub(super) async fn save_inline_mapping(
        &mut self,
        r: &mut bilibi_ui::page::LiveRequest<'_, Scope>,
        v: &Value,
    ) -> Result<()> {
        let id = v["id"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let field = v["field"].as_str().ok_or(Error::Invalid)?;
        let part = match field {
            "inventory_account_id" => "inv",
            "counterpart_account_id" => "cp",
            _ => return Err(Error::Invalid),
        };
        let key = format!("map-{id}-{part}");
        let label = if part == "inv" {
            "Inventory account"
        } else {
            "Counterpart account"
        };
        if !self.pages.allowed(r.db, r.scope, MANAGE_ACCOUNTS).await? {
            self.statuses.put(key, CommitStatus::Error(DENIED.into()));
            return Ok(());
        }
        let Some(existing) = self.mappings.iter().find(|m| m.id == id).cloned() else {
            self.statuses.put(
                key,
                CommitStatus::Error("Mapping not found. Reload the page.".into()),
            );
            return Ok(());
        };
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?.trim().to_owned();
        let Ok(acct_id) = submitted.parse::<i64>() else {
            self.statuses.put(
                key,
                CommitStatus::refusal(label, &submitted, &["must be an account"]),
            );
            return Ok(());
        };
        let (inv_id, cp_id) = if part == "inv" {
            (acct_id, existing.counterpart_account_id)
        } else {
            (existing.inventory_account_id, acct_id)
        };
        let shown = self
            .accounts
            .iter()
            .find(|a| a.id == acct_id)
            .map_or_else(|| acct_id.to_string(), view::account_label);
        match self
            .pages
            .submit(
                r.db,
                r.scope,
                r.credential,
                "inline_mapping",
                "finance.ledger.inventory.mapping.set",
                json!({
                    "account_role": existing.account_role,
                    "counterpart_role": existing.counterpart_role,
                    "inventory_account_id": inv_id,
                    "counterpart_account_id": cp_id,
                }),
            )
            .await?
        {
            Ok(_) => {
                self.statuses.put(key, CommitStatus::Saved);
            }
            Err(Failure::Refused(refusal)) => {
                let msg = refusal.message();
                self.statuses
                    .put(key, CommitStatus::refusal(label, &shown, &[&msg]));
            }
            Err(failure) => {
                self.statuses
                    .put(key, CommitStatus::Error(failure.text(label)));
            }
        }
        Ok(())
    }

    pub(super) async fn ask_remove(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        if !self.pages.allowed(db, scope, MANAGE_ACCOUNTS).await? {
            self.flash.error(DENIED);
            return Ok(());
        }
        let id = v["mapping_id"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let Some(existing) = self.mappings.iter().find(|m| m.id == id).cloned() else {
            self.flash.error("This mapping no longer exists.");
            return Ok(());
        };
        let label = role_pair_label(&existing.account_role, &existing.counterpart_role);
        match self
            .pages
            .review(
                db,
                scope,
                credential,
                "ask_remove",
                "finance.ledger.inventory.mapping.remove",
                json!({
                    "account_role": existing.account_role,
                    "counterpart_role": existing.counterpart_role,
                }),
            )
            .await?
        {
            Ok(review) => {
                self.remove_confirm = Some(RemoveConfirm {
                    account_role: existing.account_role,
                    counterpart_role: existing.counterpart_role,
                    label,
                    review,
                });
            }
            Err(failure) => self.flash.error(failure.text(&label)),
        }
        Ok(())
    }

    pub(super) async fn confirm_remove(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(confirm) = self.remove_confirm.take() else {
            return Ok(());
        };
        match self
            .pages
            .commit(
                db,
                scope,
                credential,
                "confirm_remove",
                "finance.ledger.inventory.mapping.remove",
                confirm.review,
            )
            .await?
        {
            Ok(_) => self
                .flash
                .success(format!("Removed mapping for {}.", confirm.label)),
            Err(failure) => self.flash.error(failure.text(&confirm.label)),
        }
        let _ = (confirm.account_role, confirm.counterpart_role);
        Ok(())
    }
}
