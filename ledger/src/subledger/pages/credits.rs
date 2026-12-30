//! The credit settlements of a document: the history of what was applied,
//! refunded and reversed, and the dialog that records the next one.
use super::{alert, allowed, dialog_actions, render, Grid};
use crate::dates;
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, Cell, Choice, Combobox, Fact,
    Facts, Field, FlexRow, Fold, Form, Html, InputKind, Modal, ModalWidth, SectionHeading,
    StatusKind,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

/// One module's credit settlements in words and contracts. Every value is a
/// constant of the module, never input.
#[derive(Debug)]
pub struct CreditPage {
    /// The page service, which declares `preview_credit` and `commit_credit`
    /// for the three writes in its `PageWrites`.
    pub service: &'static str,
    pub context: &'static str,
    pub apply: &'static str,
    pub refund: &'static str,
    pub reverse: &'static str,
    /// What a person holds to settle a credit.
    pub capability: &'static str,
    /// The refund as this side of the trade says it.
    pub refund_verb: &'static str,
    /// What the review calls the credit's other party.
    pub party: &'static str,
    /// The fields of an open document that hold its number and date.
    pub document_number: &'static str,
    pub document_date: &'static str,
}

impl CreditPage {
    fn contract(&self, action: &str) -> &'static str {
        match action {
            "apply" => self.apply,
            "refund" => self.refund,
            _ => self.reverse,
        }
    }

    fn verb(&self, action: &str) -> &'static str {
        match action {
            "apply" => "Apply credit",
            "refund" => self.refund_verb,
            _ => "Reverse settlement",
        }
    }
}

/// How a module writes the amounts of one credit.
pub trait CreditAmounts {
    /// An amount in the credit's currency; `None` while its decimal places
    /// are unknown, which leaves the amounts out of the review.
    fn amount(&self, value: &Value) -> Option<String>;

    /// The amount of a recorded settlement.
    fn settled(&self, event: &Value) -> String;

    /// What the review adds for a credit in a foreign currency.
    fn exchange(&self, _facts: &Value) -> Vec<(&'static str, String)> {
        Vec::new()
    }

    /// The label of the exchange rate a refund may name, when it may.
    fn refund_rate(&self) -> Option<String> {
        None
    }
}

/// The text of a contract's value, and a dash for none.
pub fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "—".into(),
        other => other.to_string(),
    }
}

fn fact(title: &'static str, value: impl AsRef<str>) -> Fact<'static> {
    Fact {
        title,
        value: Html::text(value.as_ref()),
        ..Fact::default()
    }
}

const RATE: &str = "exchange_rate";
/// The fields that show their own refusals.
const FIELDS: [&str; 6] = [
    "effective_date",
    "amount",
    "reference",
    "override_reason",
    "target_document_id",
    "cash_account_id",
];

struct Draft {
    action: String,
    values: BTreeMap<String, String>,
    fields: BTreeMap<String, Vec<String>>,
    review: Option<Review>,
}

struct Review {
    input: Value,
    facts: Value,
}

impl Draft {
    fn value(&self, key: &str) -> String {
        self.values.get(key).cloned().unwrap_or_default()
    }

    fn errors(&self, key: &str) -> Vec<String> {
        self.fields.get(key).cloned().unwrap_or_default()
    }

    /// The field that names what the settlement goes to, with its label.
    fn destination(&self) -> Option<(&'static str, &'static str)> {
        match self.action.as_str() {
            "apply" => Some(("target_document_id", "Invoice or bill")),
            "reverse" => None,
            _ => Some(("cash_account_id", "Cash or deposit account")),
        }
    }

    fn read(&mut self, event: &Value) -> Result<()> {
        self.values.extend(
            params::form_values_checked(event, "credit", params::FIELD_LIMIT)
                .map_err(Error::refused)?,
        );
        Ok(())
    }

    /// The operation's input: the filled fields, without the page's own search.
    fn input(&self, company: i64, credit: i64) -> Value {
        let mut input = json!({"company_id":company});
        for (key, value) in &self.values {
            if value.is_empty() || ["search", "settlement_id"].contains(&key.as_str()) {
                continue;
            }
            input[key] = if ["target_document_id", "cash_account_id"].contains(&key.as_str()) {
                json!(value.parse::<i64>().ok())
            } else {
                json!(value.trim())
            };
        }
        if self.action == "reverse" {
            input["settlement_id"] = json!(self.value("settlement_id").parse::<i64>().ok());
        } else {
            input["credit_document_id"] = json!(credit);
        }
        input
    }
}

pub struct CreditPanel {
    page: &'static CreditPage,
    contracts: Arc<PageContracts>,
    allowed: bool,
    context: Value,
    draft: Option<Draft>,
    settlements: Grid,
    message: Option<(StatusKind, String)>,
}

impl CreditPanel {
    pub fn new(page: &'static CreditPage, contracts: Arc<PageContracts>) -> Result<Self> {
        Ok(Self {
            page,
            contracts,
            allowed: false,
            context: Value::Null,
            draft: None,
            message: None,
            settlements: Grid::new(
                "credit-settlements",
                "credit_grid",
                "Credit settlement history",
                vec![
                    BuiltinColumn::new("date", "Date"),
                    BuiltinColumn::new("kind", "Kind"),
                    BuiltinColumn::new("amount", "Amount").right(),
                    BuiltinColumn::new("target", "Invoice or bill"),
                    BuiltinColumn::new("reference", "Reference"),
                    BuiltinColumn::new("entry", "Journal"),
                    BuiltinColumn::new("reverse", "Action"),
                ],
            )?,
        })
    }

    /// The settlement context of the credit, once it is read.
    pub fn context(&self) -> &Value {
        &self.context
    }

    pub async fn load(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        record: i64,
        kind: &str,
    ) -> Result<()> {
        self.allowed = allowed(db, scope, self.page.capability).await?;
        if kind == "opening_credit" && self.allowed {
            let search = self
                .draft
                .as_ref()
                .map(|draft| draft.value("search"))
                .unwrap_or_default();
            self.search(db, scope, record, &search).await?;
        }
        Ok(())
    }

    async fn search(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        record: i64,
        search: &str,
    ) -> Result<()> {
        let company = scope.current_company().ok_or(Error::Unauthorized)?.get();
        let mut answer = self
            .contracts
            .read(
                db,
                scope,
                self.page.context,
                &json!({"company_id":company,"credit_document_id":record,"search":search}),
            )
            .await
            .map_err(|_| Error::Invalid)?;
        self.context = answer["result"].take();
        Ok(())
    }

    /// The card of a document of this `kind` with these settlements, or
    /// nothing when there is neither history nor anything to do.
    pub fn body(&self, kind: &str, events: &[Value], amounts: &impl CreditAmounts) -> Result<Html> {
        let mut actions = Html::EMPTY;
        if kind == "opening_credit" && self.allowed {
            for action in ["apply", "refund"] {
                actions.push(&render(Button {
                    id: &format!("credit-{action}"),
                    button_type: "button",
                    event: &format!("ask_credit_{action}"),
                    body: Html::text(self.page.verb(action)),
                    ..Button::default()
                })?);
            }
        }
        if events.is_empty() && actions.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut body = render(SectionHeading {
            title: "Credit settlements",
            description:
                "Same-control applications keep the original controls and dates without posting.",
            actions,
            ..SectionHeading::default()
        })?;
        if let Some((kind, message)) = &self.message {
            body.push(&alert("credit-message", *kind, message)?);
        }
        body.push(&self.history(events, amounts)?);
        if let Some(draft) = &self.draft {
            body.push(&self.dialog(draft, amounts)?);
        }
        render(Card {
            id: "credit-settlement-card",
            body,
            ..Card::default()
        })
    }

    fn history(&self, events: &[Value], amounts: &impl CreditAmounts) -> Result<Html> {
        let rows = events
            .iter()
            .map(|event| {
                let id = text(&event["id"]);
                let reversed = events
                    .iter()
                    .any(|other| other["reverses_settlement_id"] == event["id"]);
                let button = if self.allowed && event["kind"] != "reverse" && !reversed {
                    render(Button {
                        id: &format!("credit-reverse-{}", event["id"]),
                        event: "ask_credit_reverse",
                        name: "settlement_id",
                        value: &id,
                        button_type: "button",
                        body: Html::text("Reverse"),
                        ..Button::default()
                    })?
                } else {
                    Html::text(if reversed { "Reversed" } else { "" })
                };
                let kind = text(&event["kind"]);
                let (kind, tone) = match kind.as_str() {
                    "apply" => ("Applied", BadgeKind::Success),
                    "refund" => ("Refunded", BadgeKind::Neutral),
                    "reverse" => ("Reversed", BadgeKind::Warning),
                    other => (other, BadgeKind::Neutral),
                };
                Ok(FlexRow::new(id)
                    .cell(
                        "date",
                        Cell::text(dates::display_text(&text(&event["effective_date"]))),
                    )
                    .cell("kind", Cell::text(kind))
                    .slot("kind", bilibi_ui::status_badge(tone, kind))
                    .cell("amount", Cell::text(amounts.settled(event)))
                    .cell("target", Cell::text(text(&event["target_document_id"])))
                    .cell("reference", Cell::text(text(&event["reference"])))
                    .cell(
                        "entry",
                        Cell::text(if event["entry_number"].is_null() {
                            "No posting".into()
                        } else {
                            format!("#{}", event["entry_number"])
                        }),
                    )
                    .slot("reverse", button))
            })
            .collect::<Result<Vec<_>>>()?;
        // This table has never offered hidden columns or followed the row height.
        render(self.settlements.table(rows))
    }

    fn dialog(&self, draft: &Draft, amounts: &impl CreditAmounts) -> Result<Html> {
        let verb = self.page.verb(&draft.action);
        let (body, event, submit) = match &draft.review {
            Some(review) => (
                self.review(verb, &review.facts, amounts)?,
                "commit_credit",
                verb,
            ),
            None => (
                self.fields(draft, amounts)?,
                "preview_credit",
                "Review settlement",
            ),
        };
        let mut buttons = render(Button {
            id: "credit-cancel",
            button_type: "button",
            event: "cancel_credit",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "credit-submit",
            button_type: "button",
            event,
            variant: ButtonVariant::Primary,
            body: Html::text(submit),
            ..Button::default()
        })?);
        render(Modal {
            id: "credit-settlement-modal",
            title: verb,
            cancel_event: "cancel_credit",
            width: ModalWidth::Wide,
            body: render(Form {
                id: "credit-form",
                event: "change_credit",
                change: true,
                class: "mt-4",
                body,
                actions: dialog_actions(buttons)?,
            })?,
            ..Modal::default()
        })
    }

    fn review(
        &self,
        verb: &'static str,
        facts: &Value,
        amounts: &impl CreditAmounts,
    ) -> Result<Html> {
        let mut items = vec![
            fact("Action", verb),
            fact(
                "Credit source",
                text(&facts["credit"]["source"]["document_reference"]),
            ),
            fact(self.page.party, text(&facts["credit"]["party_name"])),
            fact("Target", text(&facts["target"][self.page.document_number])),
            fact(
                "Effective date",
                dates::display_text(&text(&facts["effective_date"])),
            ),
            fact(
                "Posting",
                if facts["posts"] == true {
                    "Owned ledger entry"
                } else {
                    "No ledger entry"
                },
            ),
        ];
        for (title, key) in [
            ("Amount", "amount"),
            ("Available credit", "available_credit"),
            ("Available invoice or bill", "available_target"),
        ] {
            if key == "available_target" && facts[key].is_null() {
                continue;
            }
            if let Some(amount) = amounts.amount(&facts[key]) {
                items.push(fact(title, amount));
            }
        }
        for (title, value) in amounts.exchange(facts) {
            items.push(fact(title, value));
        }
        for account in facts["controls"].as_array().into_iter().flatten() {
            items.push(fact(
                "Account",
                format!("{} · {}", text(&account["name"]), text(&account["code"])),
            ));
        }
        let mut body = render(Facts {
            id: "credit-review-facts",
            items,
        })?;
        body.push(&render(Fold {
            id: "credit-review-details",
            title: "Review details",
            summary: "Source, posting and approval facts",
            body: Html::text(&serde_json::to_string_pretty(facts).map_err(|_| Error::Internal)?),
            open: false,
        })?);
        Ok(body)
    }

    fn fields(&self, draft: &Draft, amounts: &impl CreditAmounts) -> Result<Html> {
        let mut body = Html::EMPTY;
        let rate = amounts.refund_rate();
        for (key, label) in [
            ("effective_date", "Effective date"),
            ("amount", "Amount"),
            ("reference", "Reference"),
            ("override_reason", "Approval exception reason"),
        ] {
            if draft.action == "reverse" && key == "amount" {
                continue;
            }
            let mut field = Field::named(format!("credit[{key}]"))
                .label(label)
                .id(format!("credit-{key}"))
                .value(draft.value(key))
                .errors(draft.errors(key));
            if key != "override_reason" {
                field = field.required();
            }
            if key == "effective_date" {
                field = field.kind(InputKind::Date);
            }
            body.push(&render(field)?);
        }
        if let Some(label) = rate.as_ref().filter(|_| draft.action == "refund") {
            body.push(&render(
                Field::named(format!("credit[{RATE}]"))
                    .label(label)
                    .id(format!("credit-{RATE}"))
                    .attr("inputmode", "decimal")
                    .hint("Leave empty to use the spot rate on the refund date.")
                    .value(draft.value(RATE))
                    .errors(draft.errors(RATE)),
            )?);
        }
        if let Some((key, label)) = draft.destination() {
            if draft.action == "apply" {
                body.push(&render(
                    Field::named("credit[search]")
                        .label("Find invoice or bill")
                        .id("credit-search")
                        .value(draft.value("search")),
                )?);
            }
            body.push(&render(
                Combobox::new(format!("credit-{key}"), format!("credit[{key}]"))
                    .label(label)
                    .aria_label(label)
                    .value(draft.value(key))
                    .options(self.choices(&draft.action))
                    .errors(draft.errors(key))
                    .attrs(bilibi_ui::Attrs {
                        required: true,
                        ..bilibi_ui::Attrs::default()
                    }),
            )?);
        }
        let general = draft
            .fields
            .iter()
            .filter(|(key, _)| {
                !FIELDS.contains(&key.as_str()) && !(key.as_str() == RATE && rate.is_some())
            })
            .flat_map(|(_, messages)| messages.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        if !general.is_empty() {
            body.push(&alert("credit-errors", StatusKind::Error, &general)?);
        }
        Ok(body)
    }

    /// The open documents a credit may settle, or the accounts a refund may
    /// move through.
    fn choices(&self, action: &str) -> Vec<Choice> {
        let list = |key: &str| self.context[key].as_array().into_iter().flatten();
        if action == "apply" {
            list("targets")
                .map(|document| {
                    Choice::new(
                        text(&document[self.page.document_number]),
                        text(&document["id"]),
                    )
                    .detail(dates::display_text(&text(
                        &document[self.page.document_date],
                    )))
                })
                .collect()
        } else {
            list("cash_accounts")
                .map(|account| {
                    Choice::new(text(&account["name"]), text(&account["id"]))
                        .detail(text(&account["code"]))
                })
                .collect()
        }
    }

    /// Whether `event` opens the dialog, which starts on the module's today.
    pub fn opens(event: &Value) -> bool {
        event["type"]
            .as_str()
            .is_some_and(|event| event.starts_with("ask_credit_"))
    }

    /// Handles one of the panel's events. `today` is read only by an event
    /// that [`CreditPanel::opens`] the dialog.
    pub async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &Value,
        record: i64,
        today: String,
    ) -> Result<()> {
        let name = event["type"].as_str().ok_or(Error::Invalid)?;
        if name == "credit_grid" {
            let posted = params::string_values_checked(event, params::FIELD_LIMIT)
                .map_err(Error::refused)?;
            super::arrange([&mut self.settlements], name, &posted);
            return Ok(());
        }
        if name == "cancel_credit" {
            self.draft = None;
            return Ok(());
        }
        if !allowed(db, scope, self.page.capability).await? {
            self.message = Some((
                StatusKind::Error,
                bilibi_ui::forbidden("settle this credit"),
            ));
            return Ok(());
        }
        if let Some(action) = name.strip_prefix("ask_credit_") {
            self.draft = Some(Draft {
                action: action.into(),
                values: BTreeMap::from([
                    ("effective_date".into(), today),
                    ("settlement_id".into(), text(&event["settlement_id"])),
                ]),
                fields: BTreeMap::new(),
                review: None,
            });
            return Ok(());
        }
        let page = self.page;
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        let call = Call {
            scope,
            credential,
            service: page.service,
            event: name,
            contract: page.contract(&draft.action),
        };
        match name {
            "change_credit" => {
                let before = draft.value("search");
                draft.read(event)?;
                draft.review = None;
                let search = draft.value("search");
                if before != search {
                    draft.values.remove("target_document_id");
                    self.search(db, scope, record, &search).await?;
                }
            }
            "preview_credit" => {
                draft.read(event)?;
                let company = scope.current_company().ok_or(Error::Unauthorized)?.get();
                let input = draft.input(company, record);
                let unreviewed = || {
                    BTreeMap::from([(
                        "base".to_owned(),
                        vec![
                            "The settlement could not be reviewed. Check access and try again."
                                .to_owned(),
                        ],
                    )])
                };
                match self.contracts.preview(db, &call, input.clone()).await {
                    Ok(mut answer) => {
                        let result = &mut answer["results"][0];
                        if result["valid"] == true {
                            draft.review = Some(Review {
                                input,
                                facts: result["preview"]["result"]["changes"].take(),
                            });
                        } else {
                            draft.fields = serde_json::from_value(result["error"]["fields"].take())
                                .unwrap_or_else(|_| unreviewed());
                        }
                    }
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => draft.fields = fields,
                    Err(_) => draft.fields = unreviewed(),
                }
            }
            "commit_credit" => {
                let Some(review) = draft.review.take() else {
                    return Ok(());
                };
                match self.contracts.commit(db, &call, review.input).await {
                    Ok(_) => {
                        self.draft = None;
                        self.message =
                            Some((StatusKind::Success, "Credit settlement recorded.".into()));
                    }
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => draft.fields = fields,
                    Err(_) => {
                        draft.fields.insert(
                            "base".into(),
                            vec!["The reviewed details changed or the settlement was refused. Review it again.".into()],
                        );
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// A drill-down carries the complete amount tuple in the existing record URL.
pub fn balance_query(query: &HashMap<String, String>) -> Result<Value> {
    let mut input = json!({});
    if let Some(day) = query.get("as_of") {
        input["as_of"] = json!(day);
    }
    let pin_keys = [
        "through_entry_number",
        "through_opening_batch_id",
        "through_settlement_number",
    ];
    let supplied = pin_keys
        .iter()
        .filter(|key| query.contains_key(**key))
        .count();
    if supplied != 0 && supplied != pin_keys.len() {
        return Err(Error::Invalid);
    }
    for key in pin_keys {
        if let Some(value) = query.get(key) {
            input[key] = json!(value.parse::<i64>().map_err(|_| Error::Invalid)?);
        }
    }
    if input.as_object().is_some_and(|o| !o.is_empty()) && input["as_of"].is_null() {
        return Err(Error::Invalid);
    }
    Ok(input)
}

/// Preserve the complete captured tuple when the live host updates the URL.
pub fn balance_params(pins: &Value) -> HashMap<String, String> {
    pins.as_object()
        .into_iter()
        .flat_map(|fields| fields.iter())
        .map(|(key, value)| (key.clone(), text(value)))
        .collect()
}
