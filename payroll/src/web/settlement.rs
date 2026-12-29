//! Record a payment already made, or link the journal that recorded it.
use super::*;
use bilibi_ui::{forms::Form, Modal};
use serde_json::json;

pub(super) struct Draft {
    claim: i64,
    summary: String,
    choices: Vec<Choice>,
    has_matches: bool,
    fields: HashMap<String, String>,
}

impl Draft {
    fn new(claim: i64, data: &Value) -> Result<Self> {
        let mut choices = Vec::new();
        for e in data["matches"].as_array().ok_or(Error::Internal)? {
            let date =
                bilibi_finance_ledger::dates::display_text(e["date"].as_str().unwrap_or_default());
            let detail = e["reference"]
                .as_str()
                .or_else(|| e["description"].as_str())
                .unwrap_or_default();
            choices.push(
                Choice::new(
                    format!("Journal {} · {date}", e["number"]),
                    format!("journal-{}", e["id"]),
                )
                .detail(detail)
                .group("Link an existing journal"),
            );
        }
        let has_matches = !choices.is_empty();
        for a in data["accounts"].as_array().ok_or(Error::Internal)? {
            choices.push(
                Choice::new(
                    a["name"].as_str().ok_or(Error::Internal)?,
                    a["id"].to_string(),
                )
                .detail(a["code"].as_str().unwrap_or_default())
                .group("Post a new journal"),
            );
        }
        Ok(Self {
            claim,
            choices,
            has_matches,
            summary: format!(
                "{} · {} {}",
                data["claim"].as_str().unwrap_or_default(),
                data["amount"].as_str().unwrap_or_default(),
                data["currency"].as_str().unwrap_or_default()
            ),
            fields: HashMap::from([
                (
                    "entry_date".into(),
                    data["paid_on"].as_str().unwrap_or_default().into(),
                ),
                (
                    "reference".into(),
                    data["reference"].as_str().unwrap_or_default().into(),
                ),
            ]),
        })
    }
    fn journal(&self) -> Option<&str> {
        get(&self.fields, "payment").strip_prefix("journal-")
    }
    fn input(&self, company: i64) -> crate::Result<Value> {
        let mut input = json!({"company_id":company,"claim_id":self.claim});
        if let Some(entry) = self.journal() {
            input["entry_id"] = json!(params::positive_id(Some(entry))
                .ok_or_else(|| invalid("payment", "Choose a journal."))?);
        } else {
            let account = params::positive_id(Some(get(&self.fields, "payment")))
                .ok_or_else(|| invalid("payment", "Choose the cash or bank account used."))?;
            input["account_id"] = json!(account);
            let date = get(&self.fields, "entry_date");
            if date.parse::<jiff::civil::Date>().is_err() {
                return Err(invalid("entry_date", "Enter the payment date."));
            }
            input["entry_date"] = json!(date);
            input["reference"] = json!(get(&self.fields, "reference"));
        }
        Ok(input)
    }
}

impl State {
    pub(super) fn settlement_dialog(&self, draft: &Draft) -> Result<Html> {
        let label = if draft.has_matches {
            "Account or matching journal"
        } else {
            "Paid from"
        };
        let mut payment = Combobox::new("payroll-payment", "settlement[payment]")
            .label(label)
            .aria_label(label)
            .value(get(&draft.fields, "payment"))
            .options(draft.choices.clone())
            .errors(self.field_errors("settlement", "payment"));
        payment.attrs.required = true;
        let mut body = self.dialog_alert("payroll-settlement-alert")?;
        body.push(&render(payment)?);
        let link = draft.journal().is_some();
        if !link {
            body.push(&render(
                self.field(
                    "settlement",
                    "entry_date",
                    "payroll-paid-on",
                    "Payment date",
                    &draft.fields,
                )
                .required()
                .kind(InputKind::Date),
            )?);
            body.push(&render(
                self.field(
                    "settlement",
                    "reference",
                    "payroll-payment-reference",
                    "Payment reference",
                    &draft.fields,
                )
                .attr("maxlength", "100"),
            )?);
        }
        render(Modal {
            id: "payroll-settlement-modal",
            title: "Record settlement",
            description: &draft.summary,
            cancel_event: "cancel_settlement",
            body: Form {
                id: "payroll-settlement-form",
                event: "change_settlement",
                change: true,
                class: "mt-4",
                body,
                actions: render(Actions {
                    label: if link {
                        "Link journal"
                    } else {
                        "Record settlement"
                    },
                })?,
            }
            .submit_event("record_settlement")
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
    }

    pub(super) async fn open_settlement(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        value: &Value,
    ) -> Result<()> {
        self.errors.clear();
        self.dialog_alert = None;
        self.flash = None;
        self.settlement = None;
        let Some(id) = params::positive_id(value["id"].as_str()) else {
            return Ok(());
        };
        match self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.payroll.claim.settlement_options",
                &json!({"company_id":company,"claim_id":id}),
            )
            .await
        {
            Ok(data) => {
                let draft = Draft::new(id, &data["result"])?;
                if draft.choices.is_empty() {
                    self.flash = Some((
                        StatusKind::Error,
                        "Add a cash or bank account to the chart of accounts.".into(),
                    ));
                } else {
                    self.settlement = Some(draft);
                }
            }
            Err(ContractError::Forbidden) => self.refusal("", PayrollError::Unauthorized),
            Err(ContractError::InvalidInput(map)) => {
                self.flash = Some((
                    StatusKind::Error,
                    map.into_values()
                        .flatten()
                        .next()
                        .unwrap_or_else(|| bilibi_ui::stale_record().into()),
                ))
            }
            Err(_) => self.flash = Some((StatusKind::Error, bilibi_ui::stale_record().into())),
        }
        Ok(())
    }
    pub(super) async fn edit_settlement(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        value: &Value,
        submit: bool,
    ) -> Result<()> {
        let Some(draft) = &mut self.settlement else {
            return Ok(());
        };
        let fields = match read_form(value, "settlement", &["payment", "entry_date", "reference"]) {
            Ok(fields) => fields,
            Err(e) => {
                self.refusal("settlement", e);
                return Ok(());
            }
        };
        for (key, text) in fields {
            if value.get(format!("settlement[{key}]")).is_some() {
                draft.fields.insert(key, text);
            }
        }
        self.errors.clear();
        self.dialog_alert = None;
        if !submit {
            return Ok(());
        }
        let input = match draft.input(company) {
            Ok(input) => input,
            Err(e) => {
                self.refusal("settlement", e);
                return Ok(());
            }
        };
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "record_settlement",
                "finance.payroll.claim.settle",
                input,
            )
            .await?
        {
            Written::Done(result) => {
                self.settlement = None;
                self.flash = Some((
                    StatusKind::Success,
                    format!("Claim settled in journal {}.", result["entry_number"]),
                ));
            }
            other => self.written_refusal(
                "settlement",
                other,
                "Reload the claim and check the journal.",
            ),
        }
        Ok(())
    }
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}<div class="flex w-full flex-wrap justify-end gap-2">{% call ui::button(id="payroll-settlement-cancel", button_type="button", event="cancel_settlement") %}Cancel{% endcall %}{% call ui::button(id="payroll-settlement-save", button_type="submit", variant=bilibi_ui::ButtonVariant::Primary, working="Recording…") %}{{ label }}{% endcall %}</div>"#,
    ext = "html"
)]
struct Actions {
    label: &'static str,
}
