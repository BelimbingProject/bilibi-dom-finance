//! What a subledger (Payables, Receivables, Fixed assets) shares when it takes
//! over open items at conversion and settles the credits among them.
//!
//! A module describes itself once as a [`Subledger`] and keeps only what is its
//! own: the columns of its source file, the records an item becomes, its
//! exchange-rate rules and what depends on an item. Reading the source,
//! retaining it in batches, account classification, tying the register to the
//! opening entry, the recorded decision, and posting or reversing a credit
//! settlement are here, so the modules cannot drift apart. So are the pages over
//! them ([`pages`]).
//!
//! The tables stay each module's own. This code reads and writes them only
//! under the prefix the module passes in, on the connection and in the
//! transaction it is handed, after the module has authorized the call.
mod classification;
mod clearing;
mod credits;
mod desk;
mod operations;
pub mod pages;
mod register;
mod source;
mod stages;
mod tax_facts;
mod tie_out;

pub use classification::{classifications, Classified};
pub use clearing::{cleared, Uncleared};
pub use credits::{
    record_id, CreditEvent, CreditSubledger, Instructions, Opened, PreparedSettlement,
    SettlementDraft,
};
pub use desk::{Bound, CreditDesk, Desk, OpeningDesk, Prepared, Reconciliation};
pub use operations::{
    classified_schema, credit_context_schema, credit_schema, fence, opening_context_schema,
    opening_schema, output, stage_schema, tie_out_schema, Context, ControlTieOut, Credit,
    CreditContext, Import, Stage,
};
pub use register::{Reviewed, DEPENDENTS};
pub use source::{check_currency, csv_rows, due_date, Batch, Source, MAX_SOURCE_BYTES};
pub use tax_facts::source_tax_facts;
pub use tie_out::Register;

use crate::{FieldError, LedgerError};
use bilibi_database::Error;
use serde_json::Value;

/// The control account a register ties out to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Receivables,
    Payables,
}

impl Control {
    /// How a source classifies an account as this control.
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Receivables => "receivables_control",
            Self::Payables => "payables_control",
        }
    }
    const fn name(self) -> &'static str {
        match self {
            Self::Receivables => "receivables",
            Self::Payables => "payables",
        }
    }
    const fn items(self) -> &'static str {
        match self {
            Self::Receivables => "opening invoices",
            Self::Payables => "opening bills",
        }
    }
    /// The two kinds of row that can offset each other on one control.
    const fn offsetting(self) -> &'static str {
        match self {
            Self::Receivables => "invoice and customer-credit",
            Self::Payables => "bill and supplier-credit",
        }
    }
}

/// One module's opening register: where its records are and the few words that
/// differ. Every value is a constant of the module, never input.
#[derive(Debug)]
pub struct Subledger {
    /// The module id, which owns the entries it recognizes.
    pub module: &'static str,
    /// The prefix of its tables, such as `finance_payables`.
    pub tables: &'static str,
    /// The prefix of its audit kinds, such as `finance.payables`.
    pub audit: &'static str,
    /// The transaction-local setting that holds its pending reviews.
    pub reviews: &'static str,
    /// The control its rows tie out to when its source classifies accounts;
    /// `None` for a register whose rows name their accounts and may carry
    /// `source_evidence` instead.
    pub control: Option<Control>,
    /// Refuses other bytes under a source reference that was reconciled.
    pub already_imported: &'static str,
    /// Refuses other correction instructions under that source reference.
    pub other_instructions: &'static str,
    /// Refuses staged batches whose headers differ.
    pub mixed_headers: &'static str,
}

impl Subledger {
    /// `text` with every `{t}` replaced by the module's table prefix.
    pub(crate) fn sql(&self, text: &str) -> String {
        text.replace("{t}", self.tables)
    }
}

/// Why shared subledger work refused. A module turns it into its own error, so
/// its callers keep matching the module's variants.
#[derive(Debug)]
pub enum Refusal {
    Invalid(Vec<FieldError>),
    /// An option of the module's own call is out of range.
    InvalidOption,
    Ledger(LedgerError),
    Failed(Error),
}

pub type Result<T> = std::result::Result<T, Refusal>;

impl From<LedgerError> for Refusal {
    fn from(error: LedgerError) -> Self {
        Self::Ledger(error)
    }
}
impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// A refusal of one field, for a module's own check inside shared work.
pub fn refuse(field: &'static str, message: impl Into<String>) -> Refusal {
    Refusal::Invalid(vec![FieldError::new(field, message)])
}

/// `base` with each part's own fields added.
fn merged<const N: usize>(mut base: Value, more: [Value; N]) -> Value {
    for part in more {
        if let Value::Object(fields) = part {
            for (key, value) in fields {
                base[key] = value;
            }
        }
    }
    base
}

/// An object schema with `fields` added to its properties.
fn merged_properties(mut schema: Value, fields: Value) -> Value {
    let properties = schema["properties"].take();
    schema["properties"] = merged(properties, [fields]);
    schema
}
