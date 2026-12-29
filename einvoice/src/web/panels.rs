//! The e-invoice detail page's header actions, including the registered
//! `EMBEDS` panels it mounts.
use super::{render, ADDRESS};
use crate::DocumentView;
use bilibi_finance_ledger::{header_panels, MountedPanel};
use bilibi_ui::{BackLink, Button, ButtonVariant, Html, IconButton};

pub(super) const HEADER_ACTION_SLOT: &str = "record.einvoice_document.actions";

/// The values a detail page's panels receive in `request.path`.
pub(super) fn panel_fields(d: &DocumentView) -> [(&'static str, String); 4] {
    [
        ("id", d.document.id.to_string()),
        ("document_type", d.document.document_type.clone()),
        ("status", d.status.clone()),
        ("consolidated", d.consolidated.to_string()),
    ]
}

/// Header action bar for the e-invoice detail page, including embedded panel anchors.
pub(super) struct Actions<'a> {
    pub(super) submit: bool,
    pub(super) refresh: bool,
    pub(super) cancel: bool,
    pub(super) linked_note: Option<super::linked_note::Target>,
    pub(super) pdf_href: Option<String>,
    pub(super) panels: &'a [MountedPanel],
}

impl Actions<'_> {
    pub(super) fn render(&self) -> bilibi_database::Result<Html> {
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
        html.push(&header_panels(self.panels, HEADER_ACTION_SLOT)?);
        if let Some(target) = &self.linked_note {
            html.push(&render(match target.href() {
                Some(href) => Button {
                    id: "einvoice-document-linked-note",
                    href,
                    body: Html::text(target.label()),
                    ..Button::default()
                },
                None => Button {
                    id: "einvoice-document-linked-note",
                    event: "open_linked_note",
                    button_type: "button",
                    body: Html::text(target.label()),
                    ..Button::default()
                },
            })?);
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
