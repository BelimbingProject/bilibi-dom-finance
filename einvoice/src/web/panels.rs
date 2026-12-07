//! Resolves registered `EMBEDS` header and footer panels for an e-invoice document.
use super::{render, ADDRESS};
use crate::DocumentView;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, Viewer, EMBEDS},
    Contribution,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::PanelSpec, BackLink, Button, ButtonVariant, Html, IconButton, LivePanelAnchor,
    LivePanelStack,
};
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
                kind: "finance/einvoice.document"
            }
        ) {
            panels.push(RecordPanel {
                id: format!(
                    "einvoice-document-panel-{}",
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

pub(super) const HEADER_ACTION_SLOT: &str = "record.einvoice_document.actions";

#[derive(Clone)]
pub(super) struct DocPanel {
    pub(super) slot: &'static str,
    pub(super) spec: PanelSpec,
}

pub(super) async fn resolve_panels(
    db: &Db,
    scope: &Scope,
    available: &[RecordPanel],
    view: &DocumentView,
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
    let d = &view.document;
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
                    ("document_type".into(), d.document_type.clone()),
                    ("status".into(), view.status.clone()),
                    ("consolidated".into(), view.consolidated.to_string()),
                    ("panel".into(), panel.id.clone()),
                ]
                .into(),
                query: HashMap::new(),
            },
        })
        .collect())
}

/// Header action bar for the e-invoice detail page, including embedded panel anchors.
pub(super) struct Actions<'a> {
    pub(super) submit: bool,
    pub(super) refresh: bool,
    pub(super) cancel: bool,
    pub(super) pdf_href: Option<String>,
    pub(super) panels: &'a [DocPanel],
}

impl Actions<'_> {
    pub(super) fn render(&self) -> Result<Html> {
        let mut html = render(BackLink {
            href: ADDRESS,
            id: "einvoice-document-back",
            title: "Back to e-invoices",
            ..BackLink::default()
        })?;
        let mut icon = |id: &str, icon: &str, label: &str, event: &str, href: &str| {
            render(IconButton {
                id,
                event,
                href,
                button_type: if href.is_empty() { "button" } else { "" },
                title: label,
                ..IconButton::new(icon, label)
            })
            .map(|button| html.push(&button))
        };
        if self.refresh {
            icon(
                "einvoice-document-refresh",
                "arrow-path",
                "Refresh status",
                "refresh",
                "",
            )?;
        }
        if self.cancel {
            icon(
                "einvoice-document-open-cancel",
                "x-mark",
                "Cancel document",
                "open_cancel",
                "",
            )?;
        }
        icon(
            "einvoice-document-generate-pdf",
            "document-plus",
            "Generate PDF",
            "generate_pdf",
            "",
        )?;
        if let Some(link) = &self.pdf_href {
            icon(
                "einvoice-document-download-pdf",
                "arrow-down-tray",
                "Download PDF",
                "",
                link,
            )?;
        }
        for panel in self.panels.iter().filter(|p| p.slot == HEADER_ACTION_SLOT) {
            html.push(&render(LivePanelAnchor { id: &panel.spec.id })?);
        }
        if self.submit {
            html.push(&render(Button {
                id: "einvoice-document-submit",
                event: "submit",
                button_type: "button",
                variant: ButtonVariant::Primary,
                body: Html::text("Submit to authority"),
                ..Button::default()
            })?);
        }
        Ok(html)
    }
}

pub(super) fn render_bottom_panels(panels: &[DocPanel]) -> Result<Html> {
    let ids: Vec<&str> = panels
        .iter()
        .filter(|p| p.slot != HEADER_ACTION_SLOT)
        .map(|p| p.spec.id.as_str())
        .collect();
    if ids.is_empty() {
        Ok(Html::EMPTY)
    } else {
        render(LivePanelStack {
            parts: &[],
            panel_ids: &ids,
        })
    }
}
