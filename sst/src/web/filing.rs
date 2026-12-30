//! A finalised return's filing on its page: the acknowledgements recorded for
//! this version and the ones it amends, and the dialog that records one
//! (`finance.sst.filing.record`). The page holds the dialog's draft.
use super::{
    columns, denied, dialog_actions, flex_table, format as f, render, Pages, Written, INDEX,
};
use crate::{ReturnReport, ReturnStatus, SstError};
use askama::Template;
use bilibi_database::{Db, Result};
use bilibi_finance_ledger::{dates, FieldError, People};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Cell, Choice, Combobox, CreateButton, EmptyState, Field, FlexRow, Html, InputKind,
    ListColumns, StatusKind,
};
use std::collections::HashMap;

const FIELDS: [&str; 3] = ["filed_as", "filed_on", "acknowledgement"];

pub(super) struct Filings {
    pub columns: ListColumns,
    draft: Option<Draft>,
}

#[derive(Default)]
struct Draft {
    values: HashMap<&'static str, String>,
    errors: Vec<FieldError>,
    /// A refusal with no field of its own.
    alert: Option<String>,
}

/// The "Filing" card.
pub(super) struct Card {
    pub table: Html,
    pub add: Html,
}

/// The "Record filing" dialog.
pub(super) struct Dialog {
    pub description: String,
    pub alert: Option<Html>,
    pub fields: Vec<Html>,
    pub actions: Html,
}

impl Filings {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            columns: columns(
                "sst-return-filings-table",
                &[
                    ("version", "Version"),
                    ("filed_as", "Filed as"),
                    ("filed_on", "Filed on"),
                    ("acknowledgement", "Acknowledgement number"),
                    ("by", "Recorded by"),
                ],
                &[],
            )?,
            draft: None,
        })
    }

    pub(super) fn open(&mut self, report: &ReturnReport) {
        let filed_as = if report.tax_return.amends_return_id.is_some() {
            "amendment"
        } else {
            "original"
        };
        self.draft = Some(Draft {
            values: HashMap::from([("filed_as", filed_as.to_owned())]),
            ..Draft::default()
        });
    }

    pub(super) fn close(&mut self) {
        self.draft = None;
    }

    pub(super) fn change(&mut self, v: &serde_json::Value) {
        if let Some(draft) = &mut self.draft {
            draft.values = FIELDS
                .into_iter()
                .map(|key| {
                    let value = v[format!("filing[{key}]")].as_str().unwrap_or_default();
                    (key, value.to_owned())
                })
                .collect();
        }
    }

    pub(super) fn alert(&self) -> Option<&str> {
        self.draft.as_ref()?.alert.as_deref()
    }

    /// Records the draft; answers the success message and closes the dialog,
    /// or keeps it open with the refusal.
    pub(super) async fn submit(
        &mut self,
        pages: &Pages,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        return_id: i64,
        v: &serde_json::Value,
    ) -> Result<Option<String>> {
        self.change(v);
        let Some(draft) = &mut self.draft else {
            return Ok(None);
        };
        let mut input = serde_json::json!({ "return_id": return_id });
        // A blank field is left out, so the refusal says it is required.
        for key in FIELDS {
            if let Some(value) = draft.values.get(key).filter(|v| !v.is_empty()) {
                input[key] = serde_json::json!(value);
            }
        }
        draft.errors.clear();
        draft.alert = None;
        match pages
            .write(
                db,
                scope,
                credential,
                "record_filing",
                "finance.sst.filing.record",
                input,
            )
            .await?
        {
            Written::Done(result) => {
                let version = result["record"]["version"].as_i64().unwrap_or_default();
                self.draft = None;
                return Ok(Some(format!("Filing recorded for version {version}.")));
            }
            Written::Invalid { fields, rest } => {
                draft.alert = (!rest.is_empty()).then(|| rest.join(" "));
                draft.errors = fields;
            }
            Written::Forbidden => draft.alert = Some(denied()),
            Written::NotFound => draft.alert = Some(f::refusal(&SstError::ReturnNotFound)),
            Written::Refused(message) => draft.alert = Some(message),
        }
        Ok(None)
    }

    /// The card of a finalised return; `None` otherwise.
    pub(super) fn card(
        &self,
        report: &ReturnReport,
        people: &People,
        can_record: bool,
    ) -> Result<Option<Card>> {
        if report.tax_return.status != ReturnStatus::Finalised {
            return Ok(None);
        }
        let mut rows = Vec::new();
        for filing in &report.filings {
            let mut row = FlexRow::new(filing.id.to_string());
            row.dom_id = Some(format!("filing-{}", filing.filing_number));
            row = row.slot(
                "version",
                render(Version {
                    version: filing.version,
                    number: filing.return_number,
                    href: (filing.return_id != report.tax_return.id)
                        .then(|| format!("{INDEX}/returns/{}", filing.return_id)),
                })?,
            );
            rows.push(
                row.cell(
                    "filed_as",
                    Cell::text(match filing.filed_as {
                        crate::FiledAs::Original => "Original",
                        crate::FiledAs::Amendment => "Amendment",
                    }),
                )
                .cell("filed_on", Cell::text(dates::display(filing.filed_on)))
                .cell(
                    "acknowledgement",
                    Cell::text(filing.acknowledgement.clone()),
                )
                .cell(
                    "by",
                    Cell::text(people.who(
                        Some(filing.recorded_by_user_id),
                        filing.recorded_by_impersonator_id,
                    )),
                ),
            );
        }
        let add = can_record
            .then(|| {
                render(CreateButton {
                    noun: "Filing",
                    id: "sst-filing-new",
                    event: "new_filing",
                    button_type: "button",
                    ..CreateButton::default()
                })
            })
            .transpose()?
            .unwrap_or(Html::EMPTY);
        let mut table = flex_table(
            &self.columns,
            "filings_grid",
            "Filing",
            rows,
            Some(EmptyState::missing(
                "No filing recorded",
                "No acknowledgement has been recorded for this return.",
            )),
            false,
        );
        // A phone card leads with the proof and keeps every other fact.
        table.phone_columns = vec!["acknowledgement", "version", "filed_as", "filed_on", "by"];
        Ok(Some(Card {
            table: render(table)?,
            add,
        }))
    }

    pub(super) fn dialog(&self, report: &ReturnReport, can_record: bool) -> Result<Option<Dialog>> {
        let r = &report.tax_return;
        let Some(draft) = self
            .draft
            .as_ref()
            .filter(|_| can_record && r.status == ReturnStatus::Finalised)
        else {
            return Ok(None);
        };
        let value = |key: &str| draft.values.get(key).map_or("", String::as_str);
        let errors = |key: &str| -> Vec<String> {
            draft
                .errors
                .iter()
                .filter(|e| e.field == key)
                .map(|e| e.message.clone())
                .collect()
        };
        let field = |key: &str, id: &str, label: &str| {
            Field::in_form("filing", key)
                .id(id)
                .label(label)
                .value(value(key))
                .errors(errors(key))
                .required()
        };
        let mut filed_as = Combobox::new("filing-filed-as", "filing[filed_as]")
            .label("Filed as")
            .aria_label("Filed as")
            .value(value("filed_as"))
            .options(vec![
                Choice::new("Original", "original"),
                Choice::new("Amendment", "amendment"),
            ])
            .errors(errors("filed_as"));
        filed_as.attrs.required = true;
        Ok(Some(Dialog {
            description: format!(
                "A filing of return {}, version {} cannot be edited, only recorded again.",
                r.return_number,
                r.version.unwrap_or_default()
            ),
            alert: draft
                .alert
                .as_ref()
                .map(|message| {
                    render(Alert {
                        kind: StatusKind::Error,
                        id: "sst-filing-alert",
                        class: "",
                        body: Html::text(message),
                    })
                })
                .transpose()?,
            fields: vec![
                render(filed_as)?,
                render(field("filed_on", "filing-filed-on", "Filed on").kind(InputKind::Date))?,
                render(
                    field(
                        "acknowledgement",
                        "filing-acknowledgement",
                        "Acknowledgement number",
                    )
                    .attr("maxlength", "100"),
                )?,
            ],
            actions: dialog_actions("sst-filing", "close_filing", "Record filing", "Recording…")?,
        }))
    }
}

#[derive(Template)]
#[template(
    source = r#"{% if let Some(href) = href %}<a class="underline" href="{{ href }}">{{ version }} (return {{ number }})</a>{% else %}{{ version }}{% endif %}"#,
    ext = "html"
)]
struct Version {
    version: i64,
    number: i64,
    href: Option<String>,
}
