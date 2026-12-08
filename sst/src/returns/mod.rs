//! Bilimbi.Finance.Sst.Returns: a company's SST returns. Opening one for a
//! taxable period, adjusting it while open, finalising it into a stored
//! snapshot, discarding it, and amending a finalised one with a new return
//! for the same period. Nothing is updated or deleted: a return's status is
//! its events', and an adjustment is withdrawn by an appended row.
use crate::figures::Period;
use crate::form::{self, BoxFigure};
use crate::registrations::{self, Registration};
use crate::store::{self, Table};
use crate::*;
use bilibi_database::Db;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// How many times finalising reads the figures again when a mapping or one
/// of the return's adjustments was recorded between the reading and the lock.
mod adjustments;
mod finalising;
mod lifecycle;
mod loading;
mod rows;
mod types;

pub use types::*;

pub(crate) use rows::read_returns;
