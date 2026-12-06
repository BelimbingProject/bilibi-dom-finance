//! The dimension controls of a figure page: narrow to some values of one
//! analytical dimension, and split into a column per value. A page keeps them
//! in its address (`dimension`, `values`, `breakdown`), posts them from a
//! toolbar, and asks its contract with [`DimensionControls::apply`], so a
//! person and an agent send the same input (see
//! [`crate::DimensionView::from_input`]).
use crate::{DimensionSlice, DimensionView};
use bilibi_ui::{Choice, MultiSelect, ToolbarControl};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

/// The value a person picks for "lines with no value of this dimension".
/// It is not a value code, so it can never collide with one.
pub const NO_VALUE_CHOICE: &str = "~none";

const MAX_VALUES: usize = crate::MAX_SLICE_VALUES;

/// A dimension or one of its values, as the dimension contracts list them.
#[derive(Clone, Debug, Deserialize)]
pub struct Named {
    pub id: i64,
    pub code: String,
    pub name: String,
}

impl Named {
    /// The `records` of a dimension or dimension value list.
    pub fn parse(records: &Value) -> Vec<Named> {
        serde_json::from_value(records.clone()).unwrap_or_default()
    }
}

/// The dimension filter and breakdown a page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DimensionControls {
    pub dimension: Option<String>,
    pub values: Vec<String>,
    pub include_untagged: bool,
    pub breakdown: Option<String>,
}

fn dimension_code(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()
        && text.len() <= 32
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
    .then(|| text.to_owned())
}

fn value_code(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()
        && text.len() <= 50
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    .then(|| text.to_owned())
}

impl DimensionControls {
    /// What the address says; anything malformed is dropped.
    pub fn from_query(query: &HashMap<String, String>) -> Self {
        let mut controls = Self {
            dimension: query.get("dimension").and_then(|c| dimension_code(c)),
            breakdown: query.get("breakdown").and_then(|c| dimension_code(c)),
            ..Self::default()
        };
        controls.set_values(query.get("values").map_or("", String::as_str).split(','));
        controls.include_untagged |= query.get("untagged").is_some_and(|v| v == "1");
        controls.normalize();
        controls
    }

    /// What a toolbar event posted: the `filters[...]` values, as text or a
    /// list.
    pub fn from_event(payload: &Value) -> Self {
        let mut controls = Self::default();
        let Some(object) = payload.as_object() else {
            return controls;
        };
        let text = |name: &str| {
            object
                .get(&format!("filters[{name}]"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        controls.dimension = text("dimension").and_then(|c| dimension_code(&c));
        controls.breakdown = text("breakdown").and_then(|c| dimension_code(&c));
        for (key, value) in object {
            if key.starts_with("filters[values]") {
                match value {
                    Value::String(joined) => controls.set_values(joined.split(',')),
                    Value::Array(items) => {
                        controls.set_values(items.iter().filter_map(Value::as_str));
                    }
                    _ => {}
                }
            }
        }
        controls.normalize();
        controls
    }

    fn set_values<'a>(&mut self, codes: impl Iterator<Item = &'a str>) {
        for code in codes {
            if code.trim() == NO_VALUE_CHOICE {
                self.include_untagged = true;
            } else if let Some(code) = value_code(code) {
                if !self.values.contains(&code) && self.values.len() < MAX_VALUES {
                    self.values.push(code);
                }
            }
        }
    }

    fn normalize(&mut self) {
        if self.dimension.is_none() {
            self.values.clear();
            self.include_untagged = false;
        }
    }

    /// Whether anything narrows or splits the figures.
    pub fn is_active(&self) -> bool {
        !self.view().is_empty()
    }

    /// A dimension with no value chosen yet narrows nothing; the read refuses
    /// an empty choice, so the page leaves it out until a value is picked.
    pub fn view(&self) -> DimensionView {
        let filters = match &self.dimension {
            Some(dimension) if !self.values.is_empty() || self.include_untagged => {
                vec![DimensionSlice {
                    dimension: dimension.clone(),
                    values: self.values.clone(),
                    include_untagged: self.include_untagged,
                }]
            }
            _ => Vec::new(),
        };
        DimensionView {
            filters,
            breakdown: self.breakdown.clone(),
        }
    }

    /// The address keys these controls keep.
    pub fn write_query(&self, query: &mut HashMap<String, String>) {
        for key in ["dimension", "values", "untagged", "breakdown"] {
            query.remove(key);
        }
        if let Some(dimension) = &self.dimension {
            query.insert("dimension".into(), dimension.clone());
            if !self.values.is_empty() {
                query.insert("values".into(), self.values.join(","));
            }
            if self.include_untagged {
                query.insert("untagged".into(), "1".into());
            }
        }
        if let Some(breakdown) = &self.breakdown {
            query.insert("breakdown".into(), breakdown.clone());
        }
    }

    /// Adds the contract inputs these controls stand for.
    pub fn apply(&self, input: &mut Value) {
        let view = self.view();
        if let Some(slice) = view.filters.first() {
            input["dimension"] = json!(slice.dimension);
            input["values"] = json!(slice.values);
            input["include_untagged"] = json!(slice.include_untagged);
        }
        if let Some(breakdown) = &view.breakdown {
            input["breakdown"] = json!(breakdown);
        }
    }

    /// The dimension to narrow, found among the company's.
    pub fn filter_dimension<'a>(&self, dimensions: &'a [Named]) -> Option<&'a Named> {
        let code = self.dimension.as_deref()?;
        dimensions.iter().find(|d| d.code == code)
    }

    /// The toolbar's controls: the dimension to narrow, its values (with the
    /// No value choice), and the dimension to split by. None when the company
    /// has no dimension.
    pub fn controls(
        &self,
        prefix: &str,
        dimensions: &[Named],
        values: &[Named],
    ) -> Vec<ToolbarControl> {
        if dimensions.is_empty() {
            return Vec::new();
        }
        let mut narrow = vec![Choice::new("All dimensions", "")];
        narrow.extend(dimensions.iter().map(|d| Choice::new(&d.name, &d.code)));
        let mut split = vec![Choice::new("No column breakdown", "")];
        split.extend(
            dimensions
                .iter()
                .map(|d| Choice::new(format!("By {}", d.name), &d.code)),
        );
        let mut controls = vec![ToolbarControl::select(
            &format!("{prefix}-dimension"),
            "dimension",
            "Narrow to a dimension",
            self.dimension.as_deref().unwrap_or(""),
            narrow,
        )];
        if let Some(dimension) = self.filter_dimension(dimensions) {
            let mut options: Vec<Choice> = values
                .iter()
                .map(|v| Choice::new(&v.name, &v.code).detail(&v.code))
                .collect();
            options.push(Choice::new(crate::dimensions::NO_VALUE, NO_VALUE_CHOICE));
            let mut selected = self.values.clone();
            if self.include_untagged {
                selected.push(NO_VALUE_CHOICE.into());
            }
            controls.push(ToolbarControl::multi_select(
                MultiSelect::in_form(bilibi_ui::list_state::FILTERS_FORM, "values")
                    .id(format!("{prefix}-values"))
                    .label(format!("{} values", dimension.name))
                    .placeholder(format!("Any {}", dimension.name.to_lowercase()))
                    .selection_label(":count value|:count values")
                    .searchable()
                    .options(options)
                    .values(selected),
            ));
        }
        controls.push(ToolbarControl::select(
            &format!("{prefix}-breakdown"),
            "breakdown",
            "Break columns out by a dimension",
            self.breakdown.as_deref().unwrap_or(""),
            split,
        ));
        controls
    }

    /// The `by` and `by_value` of a drill-down address: one breakdown column's
    /// dimension and value code (or [`NO_VALUE_CHOICE`]).
    fn by(query: &HashMap<String, String>) -> Option<(String, String)> {
        let dimension = query.get("by").and_then(|c| dimension_code(c))?;
        let value = query.get("by_value").map(|v| v.trim())?;
        let value = if value == NO_VALUE_CHOICE {
            value.to_owned()
        } else {
            value_code(value)?
        };
        Some((dimension, value))
    }

    /// Copies the drill-down keys of `query` (the narrowing and the clicked
    /// column) into `out`, dropping anything malformed.
    pub fn keep_drill_keys(query: &HashMap<String, String>, out: &mut HashMap<String, String>) {
        let controls = Self::from_query(query);
        controls.write_query(out);
        out.remove("breakdown");
        if let Some((dimension, value)) = Self::by(query) {
            out.insert("by".into(), dimension);
            out.insert("by_value".into(), value);
        }
    }

    /// The slices a drill-down address stands for: the narrowing, and the
    /// clicked column's value (which replaces a narrowing of the same
    /// dimension, being inside it).
    pub fn drill_slices(query: &HashMap<String, String>) -> Vec<DimensionSlice> {
        let mut slices = Self::from_query(query).view().filters;
        if let Some((dimension, value)) = Self::by(query) {
            slices.retain(|slice| slice.dimension != dimension);
            slices.push(if value == NO_VALUE_CHOICE {
                DimensionSlice {
                    dimension,
                    values: Vec::new(),
                    include_untagged: true,
                }
            } else {
                DimensionSlice {
                    dimension,
                    values: vec![value],
                    include_untagged: false,
                }
            });
        }
        slices
    }
}
