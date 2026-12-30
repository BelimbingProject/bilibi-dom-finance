//! The dialog that imports a module's opening register, on the module's own
//! record list: enter or stage the source, review it, then approve it.
use super::{
    alert, allowed, controls, controls::Controls, dialog_actions, render, Grid, ReviewBook,
};
use crate::{dates, subledger::Subledger, Money};
use bilibi_agent_api::{
    page::{Call, PageContracts},
    Error as ContractError,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveInput, LiveRequest},
    params, Alert, BadgeKind, BuiltinColumn, Button, ButtonVariant, Cell, Choice, ErrorSummary,
    Field, FlashGroup, FlexRow, Form, Html, InputKind, Modal, ModalWidth, StatusKind,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::Arc,
};

/// One module's opening dialog in words and contracts. Every value is a
/// constant of the module, never input.
#[derive(Debug)]
pub struct OpeningPage {
    /// A register with a control account classifies the opening accounts.
    pub register: &'static Subledger,
    /// The page service, which declares `preview_opening` and
    /// `import_opening` for `import` and `stage` in its `PageWrites`.
    pub service: &'static str,
    pub import: &'static str,
    pub stage: &'static str,
    pub context: &'static str,
    /// What a person holds to import.
    pub capability: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// What the import covers, above the form.
    pub covers: &'static str,
    /// Says a register is reconciled; `{register}` stands for the register's id.
    pub recorded: &'static str,
    pub currency_hint: &'static str,
    pub csv_hint: &'static str,
    /// The hint of the source evidence box; `None` for a register without one.
    pub evidence_hint: Option<&'static str>,
    /// What to check in the review, after "Review every source identifier,".
    pub check: &'static str,
    /// Says the reviewed register agrees with the opening balances.
    pub agrees: &'static str,
    /// Says what approving makes permanent.
    pub permanent: &'static str,
}

/// What only one module's dialog has: its source rows, how it writes an
/// amount and the fields no other register asks for.
pub trait OpeningRows: Sized + Send + Sync {
    const PAGE: &'static OpeningPage;

    fn new() -> Result<Self>;

    /// An amount of the book, as the module's pages write it.
    fn amount(book: &ReviewBook<'_>, amount: Money) -> String {
        amount.display(book.units)
    }

    /// The columns the source file needs, from the opening context.
    fn header(context: &Value) -> String {
        format!("CSV header: {}", header_line(&context["header"]))
    }

    /// The module's own fields, after the shared ones.
    fn fields(
        &self,
        _contracts: &PageContracts,
        _db: &mut Db,
        _scope: &Scope,
        _entered: &Entered<'_>,
    ) -> impl Future<Output = Result<Html>> + Send {
        async { Ok(Html::EMPTY) }
    }

    /// Turns the module's own fields into what its operation takes, or
    /// refuses one of them.
    fn complete(&self, _input: &mut Value) -> std::result::Result<(), (&'static str, String)> {
        Ok(())
    }

    /// The source rows under review.
    fn rows(&self, book: &ReviewBook<'_>, rows: &[Value]) -> Result<Html>;

    /// The totals of a register that has no control account.
    fn totals(&self, _book: &ReviewBook<'_>, _facts: &Value) -> Result<Html> {
        Ok(Html::EMPTY)
    }

    /// What the source retains beside its rows.
    fn evidence(&mut self, _book: &ReviewBook<'_>, _facts: &Value) -> Result<Html> {
        Ok(Html::EMPTY)
    }

    /// Rearranges the module's own tables; `false` for an event none answers to.
    fn arrange(&mut self, event: &str, posted: &HashMap<String, String>) -> bool;
}

/// The names of a header, as the first line of a CSV.
pub fn header_line(header: &Value) -> String {
    header
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

/// The form as the person last sent it, with the refusals of each field.
pub struct Entered<'a> {
    page: &'static OpeningPage,
    values: &'a Value,
    fields: &'a BTreeMap<String, Vec<String>>,
}

impl Entered<'_> {
    pub fn value(&self, key: &str) -> &str {
        self.values[key].as_str().unwrap_or("")
    }

    pub fn errors(&self, key: &str) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(path, _)| self.page.field(path) == key)
            .flat_map(|(path, messages)| {
                messages.iter().map(move |message| {
                    if path == key {
                        bilibi_ui::error_sentence(label(key), message)
                    } else {
                        bilibi_ui::error_sentence(label(key), &format!("{path}: {message}"))
                    }
                })
            })
            .collect()
    }
}

impl OpeningPage {
    /// The form field a refusal belongs to: source evidence is nested records
    /// in one box, so a refusal inside it shows on the box.
    fn field<'p>(&self, path: &'p str) -> &'p str {
        if self.evidence_hint.is_some() {
            path.split('.').next().unwrap_or(path)
        } else {
            path
        }
    }
}

fn label(key: &str) -> &str {
    match key {
        "part" => "Batch number",
        "part_count" => "Batch count",
        "replaces_batch_id" => "Register to replace",
        "reason" => "Correction reason",
        "csv" => "Source register CSV",
        "source_evidence" => "Source history and tax schedules",
        "series_id" => "Opening invoice series",
        "source_reference" => "Source reference",
        "currency_code" => "Book currency",
        controls::FIELD => "Opening account classifications",
        "override_reason" => "Approval exception reason",
        _ => key,
    }
}

/// An action the person has reviewed and may now commit.
pub(super) struct Review {
    pub(super) contract: &'static str,
    pub(super) input: Value,
    pub(super) facts: Value,
}

/// Why the opening context could not be read.
#[derive(Default)]
struct Refused {
    message: Option<String>,
    /// The opening journal is what is missing.
    opening_journal: bool,
}

pub struct OpeningDialog<R> {
    /// A register was reconciled, so the list closes the dialog and shows it.
    pub completed: bool,
    contracts: Arc<PageContracts>,
    pub(super) rows: R,
    values: Value,
    fields: BTreeMap<String, Vec<String>>,
    message: Option<(StatusKind, String)>,
    review: Option<Review>,
    pub(super) controls: Option<Controls>,
    stages: Grid,
}

impl<R: OpeningRows> OpeningDialog<R> {
    pub fn new(contracts: Arc<PageContracts>) -> Result<Self> {
        Ok(Self {
            completed: false,
            contracts,
            rows: R::new()?,
            values: json!({}),
            fields: BTreeMap::new(),
            message: None,
            review: None,
            controls: R::PAGE.register.control.map(Controls::new).transpose()?,
            stages: Grid::new(
                "conversion-stages",
                "stage_grid",
                "Retained source batches",
                vec![
                    BuiltinColumn::new("source", "Source reference"),
                    BuiltinColumn::new("batch", "Batch"),
                    BuiltinColumn::new("state", "State"),
                ],
            )?,
        })
    }

    fn entered(&self) -> Entered<'_> {
        Entered {
            page: R::PAGE,
            values: &self.values,
            fields: &self.fields,
        }
    }

    fn fail(&mut self, error: ContractError) {
        let message = match error {
            ContractError::InvalidInput(fields) => {
                self.fields = fields;
                return;
            }
            ContractError::Forbidden => {
                bilibi_ui::forbidden("import opening records in the current company")
            }
            ContractError::Backend(Error::Conflict) => bilibi_ui::stale_record().into(),
            _ => "The import could not be completed. Preview the source again or ask your administrator.".into(),
        };
        self.message = Some((StatusKind::Error, message));
    }

    async fn context(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
    ) -> bilibi_agent_api::Result<Value> {
        let mut answer = self
            .contracts
            .read(db, scope, R::PAGE.context, &json!({"company_id":company}))
            .await?;
        Ok(answer["result"].take())
    }

    /// A refused context read leaves the dialog with no form, so its refusal
    /// is the dialog's own alert, not a flash that floats over it.
    fn refused(&mut self, error: ContractError) -> Refused {
        self.fields.clear();
        self.fail(error);
        if !self.fields.is_empty() {
            self.message = Some((
                StatusKind::Error,
                self.fields
                    .values()
                    .flatten()
                    .map(|message| bilibi_ui::error_sentence("", message))
                    .collect::<Vec<_>>()
                    .join(" "),
            ));
        }
        Refused {
            message: self.message.take().map(|(_, message)| message),
            opening_journal: self.fields.contains_key("opening"),
        }
    }

    pub async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<Html> {
        let company = scope.current_company().ok_or(Error::Invalid)?.get();
        let (context, refused) = match self.context(db, scope, company).await {
            Ok(context) => (context, Refused::default()),
            Err(error) => (Value::Null, self.refused(error)),
        };
        if let Some(review) = self.review.take() {
            let page = self.review_modal(&context, &review);
            self.review = Some(review);
            return page;
        }
        let mut page = self.flash()?;
        if let Some(message) = &refused.message {
            page.push(&render(Alert {
                id: "conversion-refused",
                kind: StatusKind::Error,
                class: "mb-4",
                body: Html::text(message),
            })?);
        }
        let mut form = None;
        if !context.is_null() {
            page.push(&self.standing(&context)?);
            if allowed(db, scope, R::PAGE.capability).await? {
                form = Some(self.form(db, scope, &context).await?);
            }
        }
        // The form carries the dialog's only Cancel. Without it (the context
        // read was refused, or the person may not import) the dialog still
        // needs a way out.
        page.push(&match form {
            Some(form) => form,
            None => way_out(refused.opening_journal)?,
        });
        render(Modal {
            id: "conversion-modal",
            title: R::PAGE.title,
            description: R::PAGE.description,
            cancel_event: "close_opening",
            width: ModalWidth::Wide,
            body: page,
            ..Modal::default()
        })
    }

    fn flash(&self) -> Result<Html> {
        let mut flash = bilibi_ui::NO_FLASH;
        if let Some((kind, message)) = &self.message {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Warning => flash.warning = message,
                StatusKind::Info => flash.info = message,
            }
        }
        render(FlashGroup {
            id: "conversion-flash",
            flash,
        })
    }

    /// Where the opening stands: the entry it ties out to, the register
    /// already reconciled and the batches already staged.
    fn standing(&self, context: &Value) -> Result<Html> {
        let entry = &context["opening"]["entry"];
        let mut page = alert(
            "conversion-context",
            StatusKind::Info,
            &format!(
                "Conversion date {}. Currency {}. Opening entry {}.",
                dates::display_text(entry["entry_date"].as_str().unwrap_or("")),
                context["book"]["currency_code"].as_str().unwrap_or(""),
                entry["entry_number"]
            ),
        )?;
        if !context["batch"].is_null() {
            page.push(&alert(
                "conversion-recorded",
                StatusKind::Info,
                &R::PAGE
                    .recorded
                    .replace("{register}", &context["batch"]["id"].to_string()),
            )?);
        }
        let decisions = context["decisions"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let rows = context["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|stage| {
                let reference = stage["source_reference"].as_str().unwrap_or("");
                let (state, tone) = if decisions
                    .iter()
                    .any(|decision| decision["review"]["source_reference"] == reference)
                {
                    ("Reconciled", BadgeKind::Success)
                } else {
                    ("Staged", BadgeKind::Warning)
                };
                FlexRow::new(stage["id"].to_string())
                    .cell("source", Cell::text(reference))
                    .cell(
                        "batch",
                        Cell::text(format!("{} / {}", stage["part"], stage["part_count"])),
                    )
                    .cell("state", Cell::text(state))
                    .slot("state", bilibi_ui::status_badge(tone, state))
            })
            .collect::<Vec<_>>();
        if !rows.is_empty() {
            page.push(&self.stages.render(rows)?);
        }
        Ok(page)
    }

    async fn form(&mut self, db: &mut Db, scope: &Scope, context: &Value) -> Result<Html> {
        let book = ReviewBook::read(&Value::Null, context)?;
        if self.values["currency_code"].is_null() {
            self.values["currency_code"] = json!(book.currency);
        }
        let entered = self.entered();
        let mut fields = alert("conversion-boundary", StatusKind::Info, R::PAGE.covers)?;
        let mut summary = ErrorSummary::new("conversion-errors");
        for (path, messages) in entered.fields {
            let key = R::PAGE.field(path);
            for message in messages {
                summary.push(
                    format!("conversion-{key}"),
                    bilibi_ui::error_sentence(label(key), message),
                );
            }
        }
        fields.push(&render(summary)?);
        fields.push(&render(
            Field::in_form("conversion", "mode")
                .id("conversion-mode")
                .label("Action")
                .kind(InputKind::Select)
                .options(vec![
                    Choice::new("Import complete register", "direct"),
                    Choice::new("Stage source batch", "stage"),
                    Choice::new("Reconcile staged register", "reconcile"),
                ])
                .value(entered.values["mode"].as_str().unwrap_or("direct")),
        )?);
        let staged = context["stages"].as_array().map_or(0, Vec::len);
        fields.push(&alert("conversion-staged", StatusKind::Info, &format!("{staged} source batches retained. Stage each numbered batch under the same source reference and batch count. Reconcile with CSV empty after every batch is present. Staging commits source evidence; reconciliation creates the opening records."))?);
        fields.push(&source_fields(&entered)?);
        if self.controls.is_some() {
            fields.push(&Controls::fields(
                context,
                entered.values,
                entered.errors(controls::FIELD),
                |amount| R::amount(&book, amount),
                &book,
            )?);
        }
        fields.push(
            &self
                .rows
                .fields(&self.contracts, db, scope, &entered)
                .await?,
        );
        fields.push(&alert(
            "conversion-header",
            StatusKind::Info,
            &R::header(context),
        )?);
        let mut buttons = render(Button {
            button_type: "button",
            event: "close_opening",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "conversion-preview",
            button_type: "submit",
            body: Html::text("Preview action"),
            variant: ButtonVariant::Primary,
            working: "Checking…",
            ..Button::default()
        })?);
        render(Form {
            id: "conversion-form",
            event: "preview_opening",
            class: "mt-4",
            body: fields,
            actions: dialog_actions(buttons)?,
            ..Form::default()
        })
    }

    pub async fn update(&mut self, r: &mut LiveRequest<'_, Scope>) -> Result<()> {
        let LiveInput::Event(value) = r.input else {
            return Ok(());
        };
        match value["type"].as_str().unwrap_or("") {
            "preview_opening" => self.preview(r, value).await?,
            "import_opening" => self.import(r).await,
            "cancel_opening" => self.review = None,
            "clear-flash" => {
                if self
                    .message
                    .as_ref()
                    .is_some_and(|(kind, _)| value["key"].as_str() == Some(kind.name()))
                {
                    self.message = None;
                }
            }
            event => {
                let posted = params::string_values_checked(value, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let known = super::arrange([&mut self.stages], event, &posted)
                    || self
                        .controls
                        .as_mut()
                        .is_some_and(|controls| controls.arrange(event, &posted))
                    || self.rows.arrange(event, &posted);
                if !known {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }

    async fn preview(&mut self, r: &mut LiveRequest<'_, Scope>, value: &Value) -> Result<()> {
        self.review = None;
        self.fields.clear();
        let mut form = value.clone();
        let classified = self.controls.is_some().then(|| controls::posted(&mut form));
        self.values = json!(params::form_values_checked(
            &form,
            "conversion",
            crate::subledger::MAX_SOURCE_BYTES,
        )
        .map_err(Error::refused)?);
        let company = r.scope.current_company().map(|id| id.get());
        let mode = self.values["mode"].as_str().unwrap_or("").to_owned();
        if let Some(classified) = classified {
            self.values[controls::FIELD] = classified;
            if let (Some(company), "stage" | "reconcile") = (company, mode.as_str()) {
                match self.context(r.db, r.scope, company).await {
                    Ok(context) => {
                        if let Some(retained) =
                            controls::retained(&context, &self.values["source_reference"])
                        {
                            self.values[controls::FIELD] = Value::Object(retained);
                        }
                    }
                    Err(error) => {
                        self.fail(error);
                        return Ok(());
                    }
                }
            }
        }
        let input = match self.input(company, &mode) {
            Ok(input) => input,
            Err((field, message)) => {
                self.fields.insert(field.into(), vec![message]);
                return Ok(());
            }
        };
        let contract = if mode == "stage" {
            R::PAGE.stage
        } else {
            R::PAGE.import
        };
        let call = Call {
            scope: r.scope,
            credential: r.credential,
            service: R::PAGE.service,
            event: "preview_opening",
            contract,
        };
        match self.contracts.preview(r.db, &call, input.clone()).await {
            Ok(mut answer) => {
                let result = &mut answer["results"][0];
                if result["valid"] == true {
                    self.review = Some(Review {
                        contract,
                        input,
                        facts: result["preview"]["result"]["changes"].take(),
                    });
                } else {
                    self.fields = serde_json::from_value(result["error"]["fields"].take())
                        .unwrap_or_else(|_| BTreeMap::from([("base".into(), vec!["The opening source could not be reviewed. Check permissions and source data.".into()])]));
                }
            }
            Err(error) => self.fail(error),
        }
        Ok(())
    }

    /// The operation's input: the form without its empty and page-only fields.
    fn input(
        &self,
        company: Option<i64>,
        mode: &str,
    ) -> std::result::Result<Value, (&'static str, String)> {
        let mut input = self.values.clone();
        input["company_id"] = json!(company);
        self.rows.complete(&mut input)?;
        if self.controls.is_some() {
            input[controls::FIELD] = controls::operation(&input[controls::FIELD]);
        }
        if let Some(object) = input.as_object_mut() {
            object.remove("mode");
            for key in ["part", "part_count", "replaces_batch_id"] {
                let number = object
                    .remove(key)
                    .and_then(|value| value.as_str()?.parse::<i64>().ok());
                if let Some(number) = number {
                    object.insert(key.into(), json!(number));
                }
            }
            for key in ["override_reason", "reason"] {
                if object.get(key).is_some_and(|value| value == "") {
                    object.remove(key);
                }
            }
            if mode == "reconcile" {
                object.insert("staged".into(), json!(true));
            }
        }
        Ok(input)
    }

    async fn import(&mut self, r: &mut LiveRequest<'_, Scope>) {
        let Some(review) = self.review.take() else {
            return;
        };
        let call = Call {
            scope: r.scope,
            credential: r.credential,
            service: R::PAGE.service,
            event: "import_opening",
            contract: review.contract,
        };
        match self.contracts.commit(r.db, &call, review.input).await {
            Ok(_) => {
                self.completed = review.contract != R::PAGE.stage;
                self.message = Some((
                    StatusKind::Success,
                    if self.completed {
                        "The opening register was reconciled. Prior source evidence is retained."
                    } else {
                        "The source batch was committed. Continue staging or reconcile the complete register."
                    }
                    .into(),
                ));
            }
            Err(error) => self.fail(error),
        }
    }
}

/// The way out of a dialog without a form. A refusal that waits on the
/// opening journal says where to approve it.
fn way_out(opening_journal: bool) -> Result<Html> {
    let mut buttons = render(Button {
        id: "conversion-close",
        button_type: "button",
        event: "close_opening",
        body: Html::text("Close"),
        ..Button::default()
    })?;
    if opening_journal {
        buttons.push(&render(Button {
            id: "conversion-opening-journal",
            href: "/finance/ledger/opening-balances",
            variant: ButtonVariant::Primary,
            body: Html::text("Go to opening balances"),
            ..Button::default()
        })?);
    }
    dialog_actions(buttons)
}

/// The fields every register's source has.
fn source_fields(entered: &Entered<'_>) -> Result<Html> {
    let page = entered.page;
    let mut fields = Html::EMPTY;
    for (key, kind, hint) in [
        (
            "source_reference",
            InputKind::Text,
            "A permanent identifier for this complete source export; preserve it when retrying.",
        ),
        ("currency_code", InputKind::Text, page.currency_hint),
        ("csv", InputKind::Textarea, page.csv_hint),
        (
            "source_evidence",
            InputKind::Textarea,
            page.evidence_hint.unwrap_or(""),
        ),
        (
            "override_reason",
            InputKind::Text,
            "Required only when overriding separation of duties with the appropriate authority.",
        ),
        (
            "part",
            InputKind::Number,
            "For staging: sequential batch number, starting at 1.",
        ),
        (
            "part_count",
            InputKind::Number,
            "For staging: total batches in this export, at most 200.",
        ),
        (
            "replaces_batch_id",
            InputKind::Number,
            "For a correction: the current reconciled register ID. Keep the same ID for all source batches.",
        ),
        (
            "reason",
            InputKind::Text,
            "Required for a correction. Preserve the prior export and explain the replacement.",
        ),
    ] {
        if key == "source_evidence" && page.evidence_hint.is_none() {
            continue;
        }
        let mut field = Field::in_form("conversion", key)
            .id(format!("conversion-{key}"))
            .label(if key == "source_evidence" {
                "Source history and tax schedules (JSON)"
            } else {
                label(key)
            })
            .kind(kind)
            .value(entered.value(key))
            .errors(entered.errors(key))
            .hint(hint);
        field = match key {
            "source_reference" => field.required(),
            "currency_code" => field.required().readonly(),
            "csv" => field.attr("rows", "12"),
            _ => field,
        };
        fields.push(&render(field)?);
    }
    Ok(fields)
}
