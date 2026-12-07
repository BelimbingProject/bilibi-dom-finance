//! Resolves registered `EMBEDS` header and footer panels for a Receivables document.
use crate::Document as Record;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, Viewer, EMBEDS},
    Contribution,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PanelSpec;
use std::collections::HashMap;

#[derive(Clone)]
pub(crate) struct RecordPanel {
    pub(crate) id: String,
    pub(crate) slot: &'static str,
    pub(crate) embed: &'static str,
    pub(crate) access: Access,
}

pub(crate) fn record_panels() -> bilibi_module_registry::Result<Vec<RecordPanel>> {
    let mut panels = Vec::new();
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
    {
        let embed = entry.get::<Embed>()?;
        if matches!(
            embed.context,
            EmbedContext::Record {
                kind: "finance/receivables.document"
            }
        ) {
            panels.push(RecordPanel {
                id: format!(
                    "receivables-document-panel-{}",
                    entry.id.replace(['.', '/'], "-")
                ),
                slot: embed.slot,
                embed: entry.id,
                access: embed.access,
            });
        }
    }
    panels.sort_by(|a, b| a.embed.cmp(b.embed));
    Ok(panels)
}

pub(in super::super) const HEADER_ACTION_SLOT: &str = "record.receivables_document.actions";

#[derive(Clone)]
pub(in super::super) struct DocPanel {
    pub(in super::super) slot: &'static str,
    pub(in super::super) spec: PanelSpec,
}

pub(super) async fn resolve_panels(
    db: &Db,
    scope: &Scope,
    available: &[RecordPanel],
    d: &Record,
) -> Result<Vec<DocPanel>> {
    let (held, is_operator, is_owner) = {
        let c = db.get().await?;
        let held = bilibi_authz::effective_capabilities(&**c, scope).await?;
        let is_operator = match bilibi_tenancy::prove_operator(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        let is_owner = match bilibi_tenancy::prove_owner(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        (held, is_operator, is_owner)
    };
    let viewer = Viewer {
        capabilities: &held,
        operator: is_operator,
        owner: is_owner,
    };
    let company_id = scope.current_company().map_or(0, |c| c.get());
    Ok(available
        .iter()
        .filter(|panel| panel.access.admits(&viewer))
        .map(|panel| DocPanel {
            slot: panel.slot,
            spec: PanelSpec {
                id: panel.id.clone(),
                embed: panel.embed.into(),
                path: [
                    ("id".into(), d.id.to_string()),
                    ("company_id".into(), company_id.to_string()),
                    ("kind".into(), d.kind.clone()),
                    ("status".into(), d.status.clone()),
                    ("opening".into(), d.opening.is_some().to_string()),
                    ("panel".into(), panel.id.clone()),
                ]
                .into(),
                query: HashMap::new(),
            },
        })
        .collect())
}
