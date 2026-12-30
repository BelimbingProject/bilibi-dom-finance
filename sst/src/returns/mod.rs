//! Bilimbi.Finance.Sst.Returns: a company's SST returns. Opening one for a
//! taxable period, adjusting it while open, finalising it into a stored
//! snapshot, discarding it, and amending a finalised one with a new return
//! for the same period, and recording the acknowledgement of a filed one.
//! Nothing is updated or deleted: a return's status is its events', and an
//! adjustment is withdrawn by an appended row.
use crate::figures::Period;
use crate::form::{self, BoxFigure};
use crate::registrations::{self, Registration};
use crate::store::{self, Table};
use crate::*;
use bilibi_database::Db;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

mod adjustments;
mod filing;
mod finalising;
mod lifecycle;
mod loading;
mod rows;
mod types;

pub use filing::{FiledAs, Filing, FilingInput};
pub use types::*;

pub(crate) use rows::read_returns;
