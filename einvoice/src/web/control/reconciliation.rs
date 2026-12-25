use super::*;

impl State {
    pub(super) async fn reconciliation_load(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let company = company(scope)?;
        self.reconciliation_mut().reconciliation = self
            .pages
            .einvoice
            .reconciliation(db, scope, company)
            .await
            .ok();
        Ok(())
    }

    pub(super) async fn reconciliation_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        let company = company(scope)?;
        match event {
            "retry_posting" | "retry_reversal" => {
                let id = params::positive_id(value["id"].as_str()).unwrap_or(0);
                let posting = event == "retry_posting";
                if !self.allowed(db, scope, SUBMIT).await?
                    || !self.allowed(db, scope, POST_ENTRIES).await?
                {
                    self.flash =
                        Some((StatusKind::Error, retry_error(&EinvoiceError::Unauthorized)));
                } else if id == 0 {
                    self.flash = Some((
                        StatusKind::Error,
                        retry_error(&EinvoiceError::DocumentNotFound),
                    ));
                } else {
                    let call = bilibi_agent_api::page::Call {
                        scope,
                        credential,
                        service: SERVICE,
                        event,
                        contract: if posting {
                            "finance.einvoice.posting.retry"
                        } else {
                            "finance.einvoice.reversal.retry"
                        },
                    };
                    self.flash = Some(
                        match self
                            .pages
                            .contracts
                            .submit(
                                db,
                                &call,
                                serde_json::json!({
                                    "company_id": company,
                                    "document_id": id,
                                }),
                            )
                            .await
                        {
                            Ok(_) => (
                                StatusKind::Success,
                                if posting {
                                    "The entry was posted."
                                } else {
                                    "The entry was reversed."
                                }
                                .into(),
                            ),
                            Err(error) => (StatusKind::Error, retry_contract_error(error)?),
                        },
                    );
                }
                self.load(db, scope).await?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn reconciliation_parts(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<Vec<Html>> {
        let Some(reconciliation) = &self.reconciliation().reconciliation else {
            return Ok(vec![unavailable(
                "reconciliation",
                "Reconciliation unavailable",
                "This company's documents cannot be read with your current access.",
            )?]);
        };
        let can_retry =
            self.allowed(db, scope, SUBMIT).await? && self.allowed(db, scope, POST_ENTRIES).await?;
        let can_settle =
            !reconciliation.unposted.is_empty() && self.allowed(db, scope, crate::SETTINGS).await?;
        let mut parts = Vec::new();
        for (index, rows, kind, title, empty, label, event) in [
            (
                0,
                &reconciliation.unposted,
                "unposted",
                "Valid, with no journal entry",
                "No entries to post.",
                "Post again",
                "retry_posting",
            ),
            (
                1,
                &reconciliation.unreversed,
                "unreversed",
                "Journal entries to reverse",
                "No entries to reverse.",
                "Reverse entry for",
                "retry_reversal",
            ),
        ] {
            let rows = rows
                .iter()
                .map(|r| {
                    let id = r.document.id;
                    let mut row =
                        document_row(&r.document, &format!("einvoice-{kind}-{id}"), self.framed)?
                            .slot(
                                "type",
                                Html::text(
                                    &Einvoice::authority()
                                        .document_type_name(&r.document.document_type),
                                ),
                            )
                            .slot(
                                "entry",
                                match r.ledger_entry_id {
                                    Some(id) => render(EntryById { id })?,
                                    None => Html::text("—"),
                                },
                            )
                            .slot(
                                "reason",
                                match (r.document.environment.as_str(), r.reason.as_deref()) {
                                    ("sandbox", Some(why)) => {
                                        Html::text(&format!("Sandbox e-invoice. {why}"))
                                    }
                                    ("sandbox", None) => Html::text("Sandbox e-invoice"),
                                    (_, Some(why)) => Html::text(why),
                                    (_, None) if kind == "unreversed" => Html::text("Cancelled"),
                                    _ => Html::text("Not attempted"),
                                },
                            );
                    // Retrying acts on this row: an icon button with its name.
                    if can_retry {
                        let tooltip = format!("{label} {}", r.document.code_number);
                        row.actions = render(IconButton {
                            id: &format!("einvoice-{}-{id}", event.replace('_', "-")),
                            event,
                            name: "id",
                            value: &id.to_string(),
                            button_type: "button",
                            title: &tooltip,
                            ..IconButton::new(
                                if kind == "unreversed" {
                                    "arrow-uturn-left"
                                } else {
                                    "arrow-path"
                                },
                                &tooltip,
                            )
                        })?;
                    }
                    Ok(row)
                })
                .collect::<Result<Vec<_>>>()?;
            // A posting refused for its accounts is fixed on the setup page,
            // where they are chosen; this section links there.
            let mut content = Html::EMPTY;
            if index == 0 && can_settle {
                content.push(&render(SettingsNote {
                    href: &format!(
                        "/finance/einvoice/setup#{}",
                        crate::web::posting_accounts::ANCHOR
                    ),
                })?);
            }
            content.push(&self.table(index, rows, title, empty, can_retry)?);
            parts.push(section(
                &format!("einvoice-{kind}"),
                title,
                "",
                true,
                content,
            )?);
        }
        Ok(parts)
    }
}

pub(crate) fn retry_error(error: &EinvoiceError) -> String {
    match error {
        EinvoiceError::LedgerFollowUpFailed(reason) => format!("It failed again: {reason}."),
        EinvoiceError::Unauthorized => bilibi_ui::forbidden("post to the ledger"),
        EinvoiceError::NotPostable => "Only a valid document can be posted.".into(),
        EinvoiceError::NotReversible => {
            "Cancel the production e-invoice before reversing its entry.".into()
        }
        EinvoiceError::CompanyArchived => "The company is archived.".into(),
        EinvoiceError::DocumentNotFound => "The document no longer exists.".into(),
        _ => "Nothing was changed. Reload the page and try again.".into(),
    }
}

fn retry_contract_error(error: bilibi_agent_api::Error) -> Result<String> {
    use bilibi_agent_api::Error as E;
    match error {
        E::Backend(e @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal)) => {
            Err(e)
        }
        E::Forbidden | E::Backend(Error::Forbidden) => {
            Ok(retry_error(&EinvoiceError::Unauthorized))
        }
        E::NotFound => Ok(retry_error(&EinvoiceError::DocumentNotFound)),
        E::Backend(Error::Conflict) => Ok(bilibi_ui::stale_record().into()),
        E::Backend(e) => Err(e),
        E::InvalidInput(fields) => Ok(fields
            .get("base")
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_else(|| retry_error(&EinvoiceError::InvalidOption))),
        _ => Ok(retry_error(&EinvoiceError::InvalidOption)),
    }
}

/// A ledger entry, linked to its journal.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="text-link hover:underline">Open journal</a>"#,
    ext = "html"
)]
struct EntryById {
    id: i64,
}

/// Where the posting accounts are chosen, above the documents they hold back.
#[derive(Template)]
#[template(
    source = r#"<p id="einvoice-unposted-settings" class="px-5 pb-3 text-sm text-ink-muted"><a href="{{ href }}" class="text-action underline">Choose the accounts</a>, then post these again.</p>"#,
    ext = "html"
)]
struct SettingsNote<'a> {
    href: &'a str,
}
