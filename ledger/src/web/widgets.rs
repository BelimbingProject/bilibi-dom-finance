//! Shared askama templates and small HTML/param helpers for ledger pages.
use super::contracts::{error_text, Refusal};
use super::view;
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision};
use bilibi_ui::{Alert, Html, StatusKind};
use jiff::Timestamp;
use serde_json::Value;

/// Dialog actions sit at the end of the row. The shared form starts its
/// action line at the left, so this row fills that line.
pub(crate) fn dialog_actions(buttons: Html) -> Result<Html> {
    render(DialogActions { buttons })
}

#[derive(Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons|safe }}</div>"#,
    ext = "html"
)]
struct DialogActions {
    buttons: Html,
}

pub(crate) fn render(template: impl Template) -> Result<Html> {
    Html::render(&template).map_err(|_| Error::Internal)
}

/// The alert at the top of a dialog: its field errors, then its notice.
pub(crate) fn dialog_alert(
    id: &str,
    refusal: &Refusal,
    placed: &[&str],
    notice: &str,
) -> Result<Html> {
    let mut messages = refusal.alert(placed);
    if !notice.is_empty() {
        messages.push(notice.to_owned());
    }
    if messages.is_empty() {
        return Ok(Html::EMPTY);
    }
    render(Alert {
        id,
        kind: StatusKind::Error,
        class: "mb-3",
        body: Html::text(&messages.join(" ")),
    })
}

/// The words of a refusal's errors on one field.
pub(crate) fn field_errors(refusal: &Refusal, field: &str) -> Vec<String> {
    refusal
        .field(field)
        .iter()
        .map(|m| error_text(field, m))
        .collect()
}

/// A timestamp from a contract answer, in the person's own display mode.
pub(crate) fn instant(display: &DisplayContext, iso: &str, id: &str) -> Result<Html> {
    let Ok(at) = iso.parse::<Timestamp>() else {
        return Ok(Html::text(iso));
    };
    let rendered = display.render(at, Format::DateTime, Precision::Minute);
    render(TimeView {
        id,
        instant: bilibi_ui::flex_table::Instant::new(
            &rendered.iso,
            &rendered.text,
            &rendered.company,
            &rendered.utc,
            rendered.mode.as_str(),
        ),
    })
}

#[derive(Template)]
#[template(
    source = "{% import \"flex_table.html\" as table %}{% call table::instant(id=id, i=instant) %}{% endcall %}",
    ext = "html"
)]
struct TimeView<'a> {
    id: &'a str,
    instant: bilibi_ui::flex_table::Instant,
}

/// Tells the workspace which record this page shows, so another tile can follow it.
#[derive(Template)]
#[template(
    source = r#"{% import "workspace.html" as workspace %}{% call workspace::announce(kind=kind, record_id=record_id) %}{% endcall %}"#,
    ext = "html"
)]
pub(crate) struct Announce<'a> {
    pub kind: &'a str,
    pub record_id: &'a str,
}

/// A figure in a table cell: right-aligned digits that line up.
#[derive(Template)]
#[template(
    source = r#"<span class="tabular-nums">{{ text }}</span>"#,
    ext = "html"
)]
pub(crate) struct Figure {
    pub text: String,
}

/// A plain link to an entry's page.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="text-link hover:underline">{{ label }}</a>"#,
    ext = "html"
)]
pub(crate) struct EntryLink<'a> {
    pub id: i64,
    pub label: &'a str,
}

/// An account named for a person: its name, then its code in muted italics,
/// both escaped. The plain-text form for a select option is
/// `view::account_label`.
#[derive(Template)]
#[template(
    source = r#"{{ name }} <span class="font-normal italic text-ink-muted">{{ code }}</span>"#,
    ext = "html"
)]
pub(crate) struct AccountName<'a> {
    pub name: &'a str,
    pub code: &'a str,
}

pub(crate) fn account_name(account: &view::Account) -> Result<Html> {
    render(AccountName {
        name: &account.name,
        code: &account.code,
    })
}

/// An account in a figures table: the name (clamped to two lines) above its
/// muted code.
#[derive(Template)]
#[template(
    source = r#"<span class="line-clamp-2">{{ name }}</span>{% if !code.is_empty() %}<span class="block text-xs font-normal tabular-nums text-ink-muted">{{ code }}</span>{% endif %}"#,
    ext = "html"
)]
pub(crate) struct StackedAccount<'a> {
    pub name: &'a str,
    pub code: &'a str,
}

pub(crate) fn stacked_account(name: &str, code: &str) -> Result<Html> {
    render(StackedAccount { name, code })
}

/// A plain link to the page of the record that owns an entry.
#[derive(Template)]
#[template(
    source = r#"<a href="{{ href }}" class="text-link hover:underline">{{ label }}</a>"#,
    ext = "html"
)]
pub(crate) struct RecordLink<'a> {
    pub href: &'a str,
    pub label: &'a str,
}

/// The page and name of the record that owns an entry ("invoice", "bill",
/// "receipt"), when its module has one; a link only, never a read of the
/// sibling's records.
pub(crate) fn owner_page(module: &str, record: &str) -> Option<(String, &'static str)> {
    let (kind, id) = record.split_once(':')?;
    let id: i64 = id.parse().ok().filter(|id| *id > 0)?;
    let (path, noun) = match (module, kind) {
        ("finance/receivables", "document") => ("/finance/receivables/invoices", "invoice"),
        ("finance/receivables", "payment") => ("/finance/receivables/receipts", "receipt"),
        ("finance/payables", "document") => ("/finance/payables/bills", "bill"),
        // Payables owns the mapping from posted payments to their requests.
        ("finance/payables", "payment") => {
            return Some((format!("/finance/payables/payments/posted-{id}"), "payment"));
        }
        ("finance/ledger", "inventory_batch") => {
            ("/finance/ledger/inventory/batches", "inventory batch")
        }
        ("finance/ledger", "contra") => ("/finance/ledger/contras", "contra settlement"),
        _ => return None,
    };
    Some((format!("{path}/{id}"), noun))
}

/// A plain link to a manual journal's page.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/{{ id }}" class="text-link hover:underline">{{ label }}</a>"#,
    ext = "html"
)]
pub(crate) struct JournalLink<'a> {
    pub id: i64,
    pub label: &'a str,
}

/// A list filter that picks one coded record (an account, a currency): a
/// searchable combobox, name first and code muted, sized like the toolbar's
/// selects and posted on the same `filters` event. `TODO(platform)`: the
/// shared `FilterToolbar` has no combobox control yet, so it sits beside it.
pub(crate) fn filter_combobox(
    id: &str,
    key: &str,
    label: &str,
    value: &str,
    all: &str,
    options: Vec<bilibi_ui::Choice>,
) -> Result<Html> {
    let mut choices = vec![bilibi_ui::Choice::new(all, "")];
    choices.extend(options);
    render(bilibi_ui::Form {
        id: &format!("{id}-filter"),
        event: "filters",
        change: true,
        class: "ui-compact-controls mb-2 w-full sm:w-fit sm:min-w-36",
        body: render(
            bilibi_ui::Combobox::new(
                id,
                format!("{}[{key}]", bilibi_ui::list_state::FILTERS_FORM),
            )
            .aria_label(label)
            .placeholder(all)
            .wrapper_class("mb-0")
            .value(value)
            .options(choices),
        )?,
        actions: Html::EMPTY,
    })
}

pub(crate) fn figure(text: &str) -> Result<Html> {
    render(Figure {
        text: text.to_owned(),
    })
}

/// The module that owns an entry, in the words a bookkeeper uses.
pub(crate) fn source_label(module: &str) -> String {
    if let Some(origin) = crate::copied::origin_for(module) {
        return origin.label.to_owned();
    }
    match module {
        "opening" => "Opening".into(),
        "finance/payables" => "Payables".into(),
        "finance/receivables" => "Receivables".into(),
        "finance/reconciliation" => "Bank reconciliation".into(),
        "finance/payroll" => "Payroll".into(),
        "finance/fixed_assets" => "Fixed assets".into(),
        "finance/einvoice" => "E-invoicing".into(),
        "finance/sst" => "Tax return".into(),
        "finance/ledger" => "Inventory".into(),
        other => other.rsplit('/').next().unwrap_or(other).replace('_', " "),
    }
}

/// The source of an owned entry, distinguishing contra settlements from
/// inventory batches within `finance/ledger`.
pub(crate) fn owner_source_label(module: &str, record: &str) -> String {
    if module == "finance/ledger" && record.starts_with("contra:") {
        "Contra settlement".into()
    } else {
        source_label(module)
    }
}

pub(crate) fn id_param(values: &std::collections::HashMap<String, String>) -> Result<i64> {
    values
        .get("id")
        .and_then(|id| id.parse().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

pub(crate) fn event_type(event: &Value) -> Result<&str> {
    event
        .get("type")
        .and_then(Value::as_str)
        .ok_or(Error::Invalid)
}

impl super::Pages {
    /// Whether new manual and opening journals require Workflow approval or
    /// post directly under the signed-in person's name. A failed lookup fails
    /// closed with a plain message instead of assuming approval is off.
    pub(crate) async fn submission_rule(
        &self,
        db: &mut bilibi_database::Db,
        scope: &bilibi_tenancy::Scope,
    ) -> Result<std::result::Result<view::SubmissionRule, String>> {
        Ok(
            match self
                .read(
                    db,
                    scope,
                    "finance.ledger.journal.submission",
                    serde_json::json!({}),
                )
                .await?
            {
                super::Read::Found(value) => view::parse(value).ok_or_else(|| {
                    "Check this company's Manual journals approval rule before continuing.".into()
                }),
                super::Read::Refused(message) if !message.is_empty() => Err(message),
                super::Read::Denied => Err(super::denied()),
                _ => Err(
                    "Check this company's Manual journals approval rule before continuing.".into(),
                ),
            },
        )
    }
}
