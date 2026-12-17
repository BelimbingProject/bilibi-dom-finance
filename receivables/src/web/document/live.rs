//! LiveState implementation for an invoice or credit note page.
use super::super::issue::{Asked, Issue};
use super::Document;
use bilibi_database::Error;
use bilibi_finance_ledger::RecordActions;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    StatusKind,
};
use serde_json::Value;
use std::collections::HashMap;

impl LiveState<Scope, Error> for Document {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let shown = matches!(r.input, LiveInput::Refresh | LiveInput::Params(_));
            match r.input {
                LiveInput::Event(v) => {
                    self.event(r.db, r.scope, r.credential, v).await?;
                }
                LiveInput::Params(query) => {
                    self.balance_input = super::super::credits::balance_query(query)?;
                    self.balance_pins = Value::Null;
                    self.requested = RecordActions::requested(query);
                }
                LiveInput::Refresh => {}
            }
            self.load(r.db, r.scope).await?;
            let taxable = self.record.as_ref().is_some_and(|d| {
                d.tax_total.is_positive()
                    || d.tax_lines
                        .iter()
                        .any(|line| line.tax_rate.is_sign_positive() && !line.tax_rate.is_zero())
            });
            if shown && taxable && self.can_issue && self.draft() && self.issuing.is_none() {
                match Issue::ask(
                    r.db,
                    &self.pages,
                    r.scope,
                    r.credential,
                    "ask_issue",
                    self.id,
                )
                .await
                {
                    Ok(Asked::Refused(message)) => self.issue_block = Some(message),
                    Ok(Asked::Ready(_)) => self.issue_block = None,
                    Err(_) => {}
                }
            }
            if let Some(action) = self.requested.take() {
                self.open(r.db, r.scope, &action).await?;
            }
            if self.record.is_none() {
                self.flash
                    .set(StatusKind::Error, "That document is no longer available.");
            }
            let redirect = self.redirect.take();
            let flash = redirect.is_some().then(|| self.flash.0.take()).flatten();
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                query: super::super::credits::balance_params(&self.balance_pins),
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }

    fn panels(&self) -> Vec<PanelSpec> {
        if self.record.is_none() || self.balance_pins.is_object() {
            return vec![];
        }
        let mut specs = vec![PanelSpec {
            id: "receivables-invoice-attachments".into(),
            embed: bilibi_finance_attachments::PANEL_EMBED.into(),
            path: [
                ("panel".into(), "receivables-invoice-attachments".into()),
                ("source".into(), "finance/receivables/document".into()),
                ("document".into(), self.id.to_string()),
            ]
            .into(),
            query: HashMap::new(),
        }];
        specs.extend(self.panels.iter().map(|panel| panel.spec.clone()));
        specs
    }
}
