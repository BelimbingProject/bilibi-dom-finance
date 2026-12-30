//! One table of a dialog with the arrangement the person gave its columns.
use super::render;
use bilibi_database::{Error, Result};
use bilibi_ui::{BuiltinColumn, FlexRow, FlexTable, Html, ListColumns};
use std::collections::HashMap;

pub struct Grid {
    id: &'static str,
    event: &'static str,
    caption: &'static str,
    columns: ListColumns,
}

impl Grid {
    /// `event` is the live event that rearranges the columns; an empty
    /// `caption` leaves the table without one.
    pub fn new(
        id: &'static str,
        event: &'static str,
        caption: &'static str,
        columns: Vec<BuiltinColumn>,
    ) -> Result<Self> {
        Ok(Self {
            id,
            event,
            caption,
            // no table: what an operation answered inside a dialog or panel, not a record list
            columns: ListColumns::mount(id, columns).map_err(|_| Error::Internal)?,
        })
    }

    pub(super) fn table(&self, rows: Vec<FlexRow>) -> FlexTable<'_> {
        let mut table = FlexTable::new(self.id, self.columns.flex_columns(), rows);
        table.event = self.event;
        table.caption = self.caption;
        table
    }

    pub fn render(&self, rows: Vec<FlexRow>) -> Result<Html> {
        let mut table = self.table(rows);
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        render(table)
    }
}

/// Rearranges every one of `grids` that answers to `event`; `false` when none
/// does. Two forms of one table share an event, so they stay arranged alike.
pub fn arrange<'a>(
    grids: impl IntoIterator<Item = &'a mut Grid>,
    event: &str,
    posted: &HashMap<String, String>,
) -> bool {
    let mut known = false;
    for grid in grids.into_iter().filter(|grid| grid.event == event) {
        grid.columns.handle(posted);
        known = true;
    }
    known
}
