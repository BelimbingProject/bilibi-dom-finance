//! The mapping dialog: the accounts a component or claim category posts to,
//! chosen in place or added as a new mapping.
use super::*;

impl State {
    /// A mapping's expense or liability account chosen in place on its row;
    /// its kind, code and direction stay as they were saved.
    pub(super) async fn save_mapping_account(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        value: &Value,
    ) -> Result<()> {
        let id = params::positive_id(value["id"].as_str()).ok_or(Error::Invalid)?;
        let field = value["field"].as_str().ok_or(Error::Invalid)?;
        let label = match field {
            "expense_account_id" => "Expense account",
            "liability_account_id" => "Liability account",
            _ => return Err(Error::Invalid),
        };
        let key = inline_key(value);
        let submitted = value["value"]
            .as_str()
            .ok_or(Error::Invalid)?
            .trim()
            .to_owned();
        let Some(account) = params::positive_id(Some(&submitted)) else {
            self.statuses.put(
                key,
                CommitStatus::refusal(label, &submitted, &["choose an account"]),
            );
            return Ok(());
        };
        let payroll = self.pages.payroll.clone();
        let mapping = match payroll.list_mappings(db, scope, company).await {
            Ok(mappings) => mappings.into_iter().find(|m| m.id == id),
            Err(e) => {
                self.statuses.put(key, CommitStatus::Error(e.to_string()));
                return Ok(());
            }
        };
        let Some(m) = mapping else {
            self.statuses.put(
                key,
                CommitStatus::Error("This mapping is no longer here.".into()),
            );
            return Ok(());
        };
        let mut input = serde_json::json!({
            "company_id": company,
            "kind": m.kind,
            "code": m.code,
            "direction": m.direction,
        });
        let expense = if field == "expense_account_id" {
            Some(account)
        } else {
            m.expense_account_id
        };
        let liability = if field == "liability_account_id" {
            Some(account)
        } else {
            m.liability_account_id
        };
        if let Some(expense) = expense {
            input["expense_account_id"] = serde_json::json!(expense);
        }
        if let Some(liability) = liability {
            input["liability_account_id"] = serde_json::json!(liability);
        }
        let status = match self
            .pages
            .write(
                db,
                scope,
                credential,
                "save_mapping_account",
                "finance.payroll.mapping.save",
                input,
            )
            .await?
        {
            Written::Done(_) => CommitStatus::Saved,
            Written::Invalid { fields, rest } => {
                let mut reasons: Vec<&str> = fields.iter().map(|e| e.message.as_str()).collect();
                if reasons.is_empty() {
                    reasons.extend(rest.iter().map(String::as_str));
                }
                CommitStatus::refusal(label, &submitted, &reasons)
            }
            Written::Forbidden => CommitStatus::Error(bilibi_ui::forbidden("do that")),
            Written::NotFound => CommitStatus::Error("This mapping is no longer here.".into()),
            Written::Refused(msg) => CommitStatus::Error(msg),
        };
        self.statuses.put(key, status);
        Ok(())
    }

    /// The "+ Mapping" dialog: a payroll component (with the direction of
    /// its lines) or a claim category, and only the accounts its direction
    /// posts to. Its kind, code and direction are fixed once saved; its
    /// accounts are changed in place on its row afterwards.
    pub(super) fn mapping_dialog(&self, expense: &[Choice], liability: &[Choice]) -> Result<Html> {
        let mut fields = vec![render(
            self.field(
                "mapping",
                "kind",
                "payroll-mapping-kind",
                "Kind",
                &self.mapping,
            )
            .kind(InputKind::Select)
            .options(choices(&[
                ("Payroll component", "component"),
                ("Claim category", "claim_category"),
            ])),
        )?];
        fields.push(render(
            self.field(
                "mapping",
                "code",
                "payroll-mapping-code",
                "Code",
                &self.mapping,
            )
            .hint("As the payroll or claims source names it.")
            .required()
            .attr("maxlength", "60"),
        )?);
        if get(&self.mapping, "kind") != "claim_category" {
            fields.push(render(
                self.field(
                    "mapping",
                    "direction",
                    "payroll-mapping-direction",
                    "Direction",
                    &self.mapping,
                )
                .kind(InputKind::Select)
                .options(choices(&[
                    ("Earning", "earning"),
                    ("Deduction", "deduction"),
                    ("Employer contribution", "employer"),
                ])),
            )?);
        }
        let (expense_needed, liability_needed) = needed(get(&self.mapping, "direction"));
        for (needed, field, label, options) in [
            (
                expense_needed,
                "expense_account_id",
                "Expense account",
                expense,
            ),
            (
                liability_needed,
                "liability_account_id",
                "Liability account",
                liability,
            ),
        ] {
            if needed {
                fields.push(render(
                    Combobox::new(
                        format!("payroll-mapping-{field}"),
                        format!("mapping[{field}]"),
                    )
                    .label(format!("{label} *"))
                    .aria_label(label)
                    .placeholder("Search accounts")
                    .value(get(&self.mapping, field))
                    .options(options.to_vec())
                    .errors(self.field_errors("mapping", field)),
                )?);
            }
        }
        let mut body = Html::EMPTY;
        for field in fields {
            body.push(&field);
        }
        render(DialogView {
            id: "payroll-mapping-modal",
            title: "New mapping",
            description: "Which accounts a payroll component or a claim category posts to.",
            cancel_event: "close_mapping",
            alert: self.dialog_alert("payroll-mapping-alert")?,
            form: render(HtmlFormView {
                id: "payroll-mapping-form",
                change: "change_mapping",
                submit: "save_mapping",
                body,
                cancel_event: "close_mapping",
                button_id: "payroll-mapping-save",
                label: "Save mapping",
                working: "Saving…",
            })?,
        })
    }
}
