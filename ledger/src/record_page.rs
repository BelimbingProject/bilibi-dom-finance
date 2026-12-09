//! The shape every Finance document page shares (an invoice, a bill, a
//! receipt, a payment), so the twins come out the same: the header leads with
//! Back, the record's own (local) actions as icon buttons, one "Non-local
//! actions" menu for what opens another record or module, and the one primary
//! verb for the record's state (on a list row, one named next-step button),
//! and the body shows the document itself on the left with a narrow summary
//! (status, amount due, payments, journal, files) on the right. Below `lg`
//! the two stack, summary first (on a phone it leads). The grid is `dir="rtl"`
//! with the summary first in the markup, so it takes the right column at `lg`;
//! both children are `dir="ltr"` so their content reads left to right.
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, Viewer, EMBEDS},
    Contribution,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::PanelSpec, AddToItem, AddToMenu, Button, Html, IconButton, LivePanelAnchor,
    LivePanelStack,
};
use std::collections::HashMap;

/// The document and its summary side by side at `lg`, summary first below it.
#[derive(Template)]
#[template(
    source = r#"<div id="{{ id }}" dir="rtl" class="grid items-start gap-4 lg:grid-cols-3"><aside id="{{ id }}-summary" dir="ltr" aria-label="Summary" class="min-w-0 space-y-4">{{ summary|safe }}</aside><div id="{{ id }}-document" dir="ltr" class="min-w-0 space-y-4 lg:col-span-2">{{ document|safe }}</div></div>"#,
    ext = "html"
)]
pub struct DocumentLayout {
    pub id: String,
    pub document: Html,
    pub summary: Html,
}

impl DocumentLayout {
    pub fn render(id: &str, document: Html, summary: Html) -> Result<Html> {
        Html::render(&DocumentLayout {
            id: id.to_owned(),
            document,
            summary,
        })
        .map_err(|_| Error::Internal)
    }
}

/// One action on a record. A non-local action opens another record or module
/// (New credit note, Record debit note, Add to…) and goes in the shared
/// "Non-local actions" menu; a local action acts on this record itself (edit,
/// void, reverse, print, discard) and is a plain icon button with its name as
/// the tooltip, never in that menu. Every action is a link, so the keyboard,
/// a phone and an agent reach it alike; one that opens this page's own dialog
/// goes to this page with `?do=<action>` ([`RecordActions::requested`]).
pub struct RecordAction {
    pub label: String,
    pub href: String,
    /// The icon of a local action; `None` for a non-local one.
    pub icon: Option<&'static str>,
    /// The row's one named next step ([`RecordAction::next`]).
    pub next: bool,
}

impl RecordAction {
    /// A non-local action: a link to another record or module.
    pub fn link(label: &str, href: impl Into<String>) -> Self {
        Self {
            label: label.to_owned(),
            href: href.into(),
            icon: None,
            next: false,
        }
    }

    /// A list row's one named next step (Record receipt on an unpaid invoice,
    /// Request payment on a posted bill): the commonest thing to do with the
    /// record in its state, drawn as a button with its words even when it
    /// opens another kind of record (captain, 2026-11-11). A row has at most
    /// one; a record page draws the same step as its primary verb instead.
    pub fn next(label: &str, href: impl Into<String>) -> Self {
        Self {
            next: true,
            ..Self::link(label, href)
        }
    }

    /// A local action on this record that is a link of its own (print,
    /// correct a draft), drawn as an icon button.
    pub fn local(icon: &'static str, label: &str, href: impl Into<String>) -> Self {
        Self {
            label: label.to_owned(),
            href: href.into(),
            icon: Some(icon),
            next: false,
        }
    }

    /// A local action that opens this page's own dialog through `?do=`,
    /// drawn as an icon button.
    pub fn here(icon: &'static str, label: &str, path: &str, action: &str) -> Self {
        Self::local(icon, label, format!("{path}?{DO}={action}"))
    }
}

/// The query parameter that opens a record page's own dialog.
pub const DO: &str = "do";

/// A record header's actions: Back first, the local actions as icon buttons,
/// the one "Non-local actions" menu (only when there is a non-local action),
/// then the one primary verb at the end of the row.
pub struct RecordActions;

impl RecordActions {
    pub fn render(
        back: Html,
        menu_id: &str,
        subject: &str,
        items: Vec<RecordAction>,
        primary: Option<Html>,
    ) -> Result<Html> {
        let mut html = back;
        let (next, items): (Vec<_>, Vec<_>) = items.into_iter().partition(|item| item.next);
        if let Some(item) = next.first() {
            html.push(
                &Html::render(&Button {
                    id: &format!("{menu_id}-next"),
                    href: &item.href,
                    class: "whitespace-nowrap",
                    body: Html::text(&item.label),
                    ..Button::default()
                })
                .map_err(|_| Error::Internal)?,
            );
        }
        let (local, items): (Vec<_>, Vec<_>) =
            items.into_iter().partition(|item| item.icon.is_some());
        for (i, item) in local.iter().enumerate() {
            let id = format!("{menu_id}-local-{i}");
            html.push(
                &Html::render(&IconButton {
                    id: &id,
                    href: &item.href,
                    title: &item.label,
                    ..IconButton::new(item.icon.unwrap_or("manage"), &item.label)
                })
                .map_err(|_| Error::Internal)?,
            );
        }
        if !items.is_empty() {
            html.push(
                &Html::render(&AddToMenu::new(
                    menu_id,
                    subject,
                    items
                        .into_iter()
                        .map(|item| AddToItem {
                            label: item.label,
                            href: item.href,
                            disabled: None,
                        })
                        .collect(),
                ))
                .map_err(|_| Error::Internal)?,
            );
        }
        if let Some(primary) = primary {
            html.push(&primary);
        }
        Ok(html)
    }

    /// A list row's named next step ([`RecordAction::next`]), its local
    /// actions as icon buttons and its one "Non-local actions" menu, or
    /// nothing when it has none of them.
    pub fn row(menu_id: &str, subject: &str, items: Vec<RecordAction>) -> Result<Html> {
        Self::render(Html::EMPTY, menu_id, subject, items, None)
    }

    /// The action an address asked this page to open (`?do=void`), if any.
    pub fn requested(query: &std::collections::HashMap<String, String>) -> Option<String> {
        query
            .get(DO)
            .filter(|action| {
                !action.is_empty()
                    && action.len() <= 40
                    && action.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            })
            .cloned()
    }
}

/// A ledger entry as a record page names it ("Journal 12"), linked to its
/// journal page, so a person can open what a document posted.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="text-link hover:underline">Journal {{ number }}</a>"#,
    ext = "html"
)]
pub struct EntryLink {
    pub id: i64,
    pub number: i64,
}

impl EntryLink {
    /// The link, or "—" while nothing is posted.
    pub fn html(id: Option<i64>, number: Option<i64>) -> Result<Html> {
        match (id, number) {
            (Some(id), Some(number)) => {
                Html::render(&EntryLink { id, number }).map_err(|_| Error::Internal)
            }
            _ => Ok(Html::text("—")),
        }
    }

    /// The same link under the entry's own words ("Receipt RCP-00001 · Acme
    /// Trading"), for a page that names what was posted, not its number.
    pub fn named(id: i64, text: &str) -> Result<Html> {
        Html::render(&NamedEntryLink { id, text }).map_err(|_| Error::Internal)
    }
}

#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="text-link hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct NamedEntryLink<'a> {
    id: i64,
    text: &'a str,
}

/// An account as a record page shows it: the name, then the code muted and
/// italic, as the combobox draws a choice (`view::account_choice`).
#[derive(Template)]
#[template(
    source = r#"<span>{{ name }}</span> <span class="italic text-ink-muted">{{ code }}</span>"#,
    ext = "html"
)]
pub struct AccountName<'a> {
    pub name: &'a str,
    pub code: &'a str,
}

impl AccountName<'_> {
    /// From a "Name · code" label; a label without a code shows as it is.
    pub fn label(label: &str) -> Result<Html> {
        match label.rsplit_once(" · ") {
            Some((name, code)) => {
                Html::render(&AccountName { name, code }).map_err(|_| Error::Internal)
            }
            None => Ok(Html::text(label)),
        }
    }
}

/// One registered embed (`EMBEDS`) a record page may mount, read once at boot:
/// the element id its panel mounts under, the slot it belongs in, the embed
/// and the access it needs.
#[derive(Clone)]
pub struct RecordPanel {
    pub id: String,
    pub slot: &'static str,
    pub embed: &'static str,
    pub access: Access,
}

/// Every embed registered for the record type `kind` (the descriptor id, such
/// as `finance/payables.payment`), named `prefix-panel-<hash>`. A record page
/// keeps the list in its `Pages` and resolves it per viewer with
/// [`resolve_panels`].
pub fn record_panels(
    kind: &str,
    prefix: &str,
) -> bilibi_module_registry::Result<Vec<RecordPanel>> {
    let mut panels = Vec::new();
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
    {
        let embed = entry.get::<Embed>()?;
        if matches!(embed.context, EmbedContext::Record { kind: k } if k == kind) {
            panels.push(RecordPanel {
                id: panel_id(prefix, entry.id),
                slot: embed.slot,
                embed: entry.id,
                access: embed.access,
            });
        }
    }
    panels.sort_by(|a, b| a.embed.cmp(b.embed));
    Ok(panels)
}

/// The element id of a contribution's panel: a short, stable digest of the
/// whole contribution id. The host refuses a page whose panel id is over 128
/// characters or repeats another, and sanitising `a.b` and `a/b` to `a-b`
/// would collide; a hash keeps distinct ids distinct and short.
fn panel_id(prefix: &str, contribution: &str) -> String {
    // FNV-1a, so the id does not depend on Rust's hasher implementation.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in contribution.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{prefix}-panel-{hash:016x}")
}

/// A registered panel this viewer may see, with the spec the host mounts.
#[derive(Clone)]
pub struct MountedPanel {
    pub slot: &'static str,
    pub spec: PanelSpec,
}

/// Resolves `available` for the viewer, filling each panel's `request.path`
/// with `fields` (the record's own facts, such as `id` and `status`) plus
/// `company_id` and `panel`. Empty when nothing is registered, before any
/// permission read. The values are an address, not proof: the panel must read
/// the record itself.
pub async fn resolve_panels(
    db: &Db,
    scope: &Scope,
    available: &[RecordPanel],
    fields: &[(&str, String)],
) -> Result<Vec<MountedPanel>> {
    if available.is_empty() {
        return Ok(Vec::new());
    }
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
        .map(|panel| {
            let mut path: HashMap<String, String> = fields
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect();
            path.insert("company_id".into(), company_id.to_string());
            path.insert("panel".into(), panel.id.clone());
            MountedPanel {
                slot: panel.slot,
                spec: PanelSpec {
                    id: panel.id.clone(),
                    embed: panel.embed.into(),
                    path,
                    query: HashMap::new(),
                },
            }
        })
        .collect())
}

/// The anchors of the panels whose slot is `header`, for a page's action bar.
pub fn header_panels(panels: &[MountedPanel], header: &str) -> Result<Html> {
    let mut html = Html::EMPTY;
    for panel in panels.iter().filter(|panel| panel.slot == header) {
        html.push(
            &Html::render(&LivePanelAnchor {
                id: &panel.spec.id,
            })
            .map_err(|_| Error::Internal)?,
        );
    }
    Ok(html)
}

/// The stack of the other panels, after `parts` (the page's sections), so the
/// gap above the first panel is the shared section gap. Empty when none.
pub fn bottom_panels(
    panels: &[MountedPanel],
    header: &str,
    parts: &[Html],
) -> Result<Html> {
    let ids: Vec<&str> = panels
        .iter()
        .filter(|panel| panel.slot != header)
        .map(|panel| panel.spec.id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(Html::EMPTY);
    }
    Html::render(&LivePanelStack {
        parts,
        panel_ids: &ids,
    })
    .map_err(|_| Error::Internal)
}
