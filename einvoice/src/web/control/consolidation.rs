use super::*;

impl State {
    pub(super) async fn consolidation_load(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let company = company(scope)?;
        let candidates = self
            .pages
            .einvoice
            .consolidation_candidates(
                db,
                scope,
                company,
                self.consolidation().month,
                Timestamp::now(),
            )
            .await
            .ok();
        self.consolidation_mut().candidates = candidates;
        Ok(())
    }

    pub(super) async fn consolidation_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        let company = company(scope)?;
        match event {
            "month" => {
                self.consolidation_mut().month = month(value["month"].as_str());
                self.load(db, scope).await?;
            }
            "issue_change" => {
                self.consolidation_mut().code_number = issue_number(value);
            }
            "issue" => {
                self.consolidation_mut().code_number = issue_number(value);
                if !self.allowed(db, scope, ISSUE).await? {
                    self.flash =
                        Some((StatusKind::Error, issue_error(&EinvoiceError::Unauthorized)));
                    self.load(db, scope).await?;
                } else if let Some(candidates) = self
                    .consolidation()
                    .candidates
                    .as_ref()
                    .filter(|c| !c.documents.is_empty())
                {
                    let call = bilibi_agent_api::page::Call {
                        scope,
                        credential,
                        service: SERVICE,
                        event: "issue",
                        contract: "finance.einvoice.consolidation.issue",
                    };
                    let doc_ids: Vec<i64> = candidates.documents.iter().map(|d| d.id).collect();
                    match self
                        .pages
                        .contracts
                        .submit(
                            db,
                            &call,
                            serde_json::json!({
                                "company_id": company,
                                "month": self.consolidation().month.strftime("%Y-%m").to_string(),
                                "code_number": self.consolidation().code_number,
                                "document_ids": doc_ids,
                            }),
                        )
                        .await
                    {
                        Ok(answer) => {
                            let record = &answer["result"]["record"];
                            let doc_id = record["id"].as_i64().ok_or(Error::Internal)?;
                            let code_number = record["code_number"].as_str().unwrap_or("");
                            self.flash = Some((
                                StatusKind::Success,
                                format!("Consolidated document {code_number} issued."),
                            ));
                            self.redirect = Some(format!("/finance/einvoice/documents/{doc_id}"));
                        }
                        Err(error) => {
                            self.flash = Some((StatusKind::Error, issue_contract_error(error)?));
                            self.load(db, scope).await?;
                        }
                    }
                } else {
                    self.flash = Some((
                        StatusKind::Error,
                        issue_error(&EinvoiceError::NothingToConsolidate),
                    ));
                    self.load(db, scope).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn consolidation_parts(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        display: &DisplayContext,
    ) -> Result<Vec<Html>> {
        let mut parts = vec![render(ConsolidationForm {
            issue: false,
            month_control_revision: self.consolidation().month_control_revision,
            field: Field::named("month")
                .id("einvoice-consolidation-month-input")
                .label("Month")
                .kind(InputKind::Month)
                .value(self.consolidation().month.strftime("%Y-%m").to_string()),
        })?];
        let Some(c) = &self.consolidation().candidates else {
            parts.push(unavailable(
                "consolidation",
                "Consolidation unavailable",
                "This company's documents cannot be read with your current access.",
            )?);
            return Ok(parts);
        };
        // The month and the deadline as calendar days in the authority's
        // own calendar, never as instants in another zone.
        let covered = format!(
            "1–{} {}",
            c.month.days_in_month(),
            bilibi_finance_ledger::dates::month(c.month)
        );
        let last_day = bilibi_finance_ledger::dates::display(
            Einvoice::authority().consolidation_last_day(c.month),
        );
        let deadline = if c.open {
            (
                "einvoice-consolidation-open",
                format!("Send it by {last_day}."),
            )
        } else if jiff::Timestamp::now() < c.until {
            (
                "einvoice-consolidation-closed",
                format!("You can send it after the month ends, until {last_day}."),
            )
        } else {
            (
                "einvoice-consolidation-closed",
                format!("The deadline passed on {last_day}."),
            )
        };
        let deadline = render(Deadline {
            deadline_id: deadline.0,
            text: &deadline.1,
        })?;
        let mut body = facts(
            "einvoice-consolidation-facts",
            vec![
                ("Covers", Html::text(&covered)),
                ("Deadline", deadline),
                (
                    "Environment",
                    Html::text(&crate::web::sentence(&c.environment)),
                ),
                ("Documents", Html::text(&c.documents.len().to_string())),
                (
                    "Tax exclusive",
                    Html::text(&bilibi_finance_ledger::Money::display_decimal(
                        c.line_extension_amount,
                        None,
                    )),
                ),
                (
                    "Tax",
                    Html::text(&bilibi_finance_ledger::Money::display_decimal(
                        c.tax_amount,
                        None,
                    )),
                ),
                (
                    "Total",
                    Html::text(&bilibi_finance_ledger::Money::display_decimal(
                        c.payable_amount,
                        None,
                    )),
                ),
            ],
        )?;
        if c.open && !c.documents.is_empty() && self.allowed(db, scope, ISSUE).await? {
            body.push(&render(ConsolidationForm {
                issue: true,
                month_control_revision: self.consolidation().month_control_revision,
                field: Field::in_form("issue", "code_number")
                    .id("einvoice-consolidation-code-number")
                    .label("Number of the consolidated document")
                    .value(&self.consolidation().code_number)
                    .required()
                    .attr("maxlength", "50"),
            })?);
        }
        parts.push(section(
            "einvoice-consolidation-summary",
            "Deadline and totals",
            "",
            false,
            body,
        )?);
        let rows = c
            .documents
            .iter()
            .map(|d| {
                let id = format!("einvoice-candidate-{}", d.id);
                let mut row = document_row(d, &id, self.framed)?;
                row = row
                    .slot(
                        "issued",
                        instant(
                            &format!("einvoice-candidate-issued-{}", d.id),
                            d.issued_at,
                            display,
                        )?,
                    )
                    .slot(
                        "buyer",
                        Html::text(d.counterparty_name.as_deref().unwrap_or_default()),
                    );
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        parts.push(section(
            "einvoice-consolidation-candidates",
            "Documents it would cover",
            "",
            true,
            self.table(
                0,
                rows,
                "Documents it would cover",
                "No document of this month is waiting to be consolidated.",
                false,
            )?,
        )?);
        if !c.refused.is_empty() {
            let rows = c
                .refused
                .iter()
                .map(|r| {
                    Ok(document_row(
                        &r.document,
                        &format!("einvoice-refused-{}", r.document.id),
                        self.framed,
                    )?
                    .slot("why", Html::text(&format!("It {}.", r.reason))))
                })
                .collect::<Result<Vec<_>>>()?;
            parts.push(section(
                "einvoice-consolidation-refused",
                "Documents that need an individual e-invoice",
                "",
                true,
                self.table(
                    1,
                    rows,
                    "Documents that need an individual e-invoice",
                    "",
                    false,
                )?,
            )?);
        }
        Ok(parts)
    }
}

fn issue_number(value: &Value) -> String {
    value["issue[code_number]"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn issue_error(error: &EinvoiceError) -> String {
    match error {
        EinvoiceError::PeriodNotEnded => {
            "The month has not ended yet; its consolidated document is issued after it ends.".into()
        }
        EinvoiceError::ConsolidationWindowClosed => {
            "The time the authority allows for this month's consolidated document has passed."
                .into()
        }
        EinvoiceError::NothingToConsolidate => {
            "No document of this month can be consolidated.".into()
        }
        EinvoiceError::CodeNumberTaken => "That number is already used in this environment.".into(),
        EinvoiceError::Unauthorized => "You do not have permission to issue documents.".into(),
        EinvoiceError::CompanyArchived => "The company is archived.".into(),
        EinvoiceError::NotConsolidatable(id) => {
            format!("Document #{id} can no longer be consolidated; reload the page.")
        }
        EinvoiceError::Invalid(fields) => {
            let mut grouped: Vec<(String, Vec<&str>)> = Vec::new();
            for field in fields {
                if let Some((_, messages)) = grouped.iter_mut().find(|(key, _)| key == &field.field)
                {
                    messages.push(&field.message);
                } else {
                    grouped.push((field.field.clone(), vec![&field.message]));
                }
            }
            let errors = grouped
                .iter()
                .map(|(key, messages)| {
                    let path = key
                        .split(['.', '[', ']'])
                        .filter(|s| !s.is_empty())
                        .map(|s| {
                            s.parse::<usize>()
                                .map_or_else(|_| s.to_owned(), |n| (n + 1).to_string())
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("{path} {}", messages.join(", "))
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("The consolidated document was refused: {errors}.")
        }
        // Do not expose database errors or internal response bodies in a flash.
        _ => "The consolidated document could not be issued.".into(),
    }
}

fn issue_contract_error(error: bilibi_agent_api::Error) -> Result<String> {
    use bilibi_agent_api::Error as E;
    match error {
        E::Backend(e @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal)) => {
            Err(e)
        }
        E::Forbidden | E::Backend(Error::Forbidden) => {
            Ok(issue_error(&EinvoiceError::Unauthorized))
        }
        E::Backend(Error::Conflict) => {
            Ok("Nothing was changed. Reload the page and try again.".into())
        }
        E::Backend(e) => Err(e),
        E::InvalidInput(fields) => {
            if let Some(base) = fields.get("base").and_then(|v| v.first()) {
                return Ok(base.clone());
            }
            let errors: Vec<crate::FieldError> = fields
                .into_iter()
                .flat_map(|(field, msgs)| {
                    msgs.into_iter()
                        .map(move |msg| crate::FieldError::new(field.clone(), msg))
                })
                .collect();
            Ok(issue_error(&EinvoiceError::Invalid(errors)))
        }
        _ => Ok(issue_error(&EinvoiceError::InvalidOption)),
    }
}

#[derive(Template)]
#[template(path = "consolidation_forms.html")]
struct ConsolidationForm {
    issue: bool,
    month_control_revision: u64,
    field: Field,
}
#[derive(Template)]
#[template(
    source = r#"<span id="{{ deadline_id }}">{{ text }}</span>"#,
    ext = "html"
)]
struct Deadline<'a> {
    deadline_id: &'a str,
    text: &'a str,
}
