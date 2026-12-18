//! LiveState implementation for an invoice or credit note page.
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
            // The issue review takes the company row. A page load does not run it.
            // The alert is set when the person chooses Issue, and dropped once the
            // draft is no longer one that can be issued.
            if !(self.can_issue && self.draft()) {
                self.issue_block = None;
            }
            if let Some(action) = self.requested.take() {
                self.open(r.db, r.scope, &action).await?;
            }
            if self.record.is_none() {
                self.flash
                    .set(StatusKind::Error, "That document is no longer available.");
            }
            let redirect = self.redirect.take();
            let flash = redirect
                .is_some()
                .then(|| self.flash.take_redirect())
                .flatten();
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                query: super::super::credits::balance_params(&self.balance_pins),
                notice: self.flash.take_notice(),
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
