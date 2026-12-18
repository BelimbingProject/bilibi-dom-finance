use crate::*;
use serde::Serialize;

pub type Result<T> = std::result::Result<T, ReconciliationError>;

/// Why a call did not happen (Bilimbi's refusal atoms and changeset errors).
#[derive(Debug, thiserror::Error)]
pub enum ReconciliationError {
    /// A missing grant, or a sibling company without tenant-wide reach.
    #[error("Access denied")]
    Unauthorized,
    /// A company the scope cannot see: missing, deleted or another tenant's.
    #[error("Not found")]
    CompanyNotFound,
    #[error("This company is archived and read-only")]
    CompanyArchived,
    #[error("The company's book is not open")]
    BookNotOpen,
    #[error("Not found")]
    BankAccountNotFound,
    /// An inactive bank account imports and reconciles no more.
    #[error("The bank account is inactive")]
    BankAccountInactive,
    #[error("Not found")]
    StatementNotFound,
    /// A limit or cursor out of range.
    #[error("Invalid option")]
    InvalidOption,
    /// Refused values, in the words a form shows beside each field.
    #[error("Invalid input")]
    Invalid(Vec<FieldError>),
    #[error("The file needs a name of at most 255 characters")]
    InvalidFileName,
    /// The same file (by SHA-256) is already statement `statement_number`.
    #[error("This file is already imported as statement {statement_number}")]
    DuplicateFile { statement_number: i64 },
    /// Lines the bank account already holds, with where.
    #[error("The file holds lines that are already imported")]
    DuplicateLines(Vec<DuplicateLine>),
    /// Rows the mapping cannot read, every one with why.
    #[error("The file holds rows the import mapping cannot read")]
    InvalidLines(Vec<LineError>),
    /// Header names the mapping needs that the file does not have.
    #[error("The file lacks the mapped columns: {}", .0.join(", "))]
    MissingHeaders(Vec<String>),
    #[error("The file holds no lines")]
    NoLines,
    /// The bank account's columns are not mapped yet: its first import maps
    /// them ([`Reconciliation::import_statement_mapped`]).
    #[error("The bank account's columns are not mapped yet")]
    MappingNotSet,
    #[error("A statement holds at most {0} lines")]
    TooManyLines(usize),
    /// The balance column does not follow from the amounts in either order.
    #[error("The running balance does not follow from the amounts at row {0}")]
    RunningBalanceMismatch(usize),
    /// Statement date range overlaps an existing statement on this bank account.
    #[error("Statement period overlaps existing statement {statement_number} ({start_date} to {end_date})")]
    PeriodOverlap {
        statement_number: i64,
        start_date: Date,
        end_date: Date,
    },
    /// Opening balance does not match the prior statement's closing balance.
    #[error("Opening balance {actual} does not match prior statement {prior_statement_number} closing balance {expected}")]
    OpeningBalanceMismatch {
        expected: Money,
        actual: Money,
        prior_statement_number: i64,
    },
    /// Closing balance does not match opening balance plus lines, or next statement's opening.
    #[error("{0}")]
    BalanceMismatch(String),
    /// Statement is covered by a finalised reconciliation and cannot accept new lines.
    #[error("That statement is covered by a finalised reconciliation and cannot be modified.")]
    StatementFinalised,
    /// Statement was imported from a bank file and cannot accept manual line additions.
    #[error("this statement came from a bank file; import a corrected file instead")]
    StatementFileBacked,
    /// Changing this statement's closing balance would break a later statement's opening balance.
    #[error(
        "Cannot change the closing balance of a statement that a later statement chains from."
    )]
    StatementBalanceChained,
    /// Uploaded statement format is not supported.
    #[error("Unsupported statement format: {0}")]
    UnsupportedFormat(String),
    /// Uploaded OFX or PDF file could not be parsed.
    #[error("{0}")]
    UnreadableFile(String),
    /// The reader accepts files of at most 5 MiB.
    #[error("The file is larger than 5 MB")]
    FileTooLarge,
    #[error("The file is not UTF-8 text")]
    NotUtf8,
    #[error("A quote in the middle of a field at row {0}")]
    StrayQuote(usize),
    #[error("A quote left open at row {0}")]
    UnterminatedQuote(usize),
    /// Source document storage refused the file or the link (an operator has
    /// not configured Base Artifacts' storage root, the file is over its
    /// limit, ...).
    #[error(transparent)]
    Attachment(AttachmentError),
    /// The ledger refused the read of its chart or book.
    #[error(transparent)]
    Ledger(LedgerError),
    #[error("Choose at least one statement line and one ledger entry.")]
    InvalidSelection,
    #[error("The statement line no longer exists.")]
    StatementLineNotFound,
    #[error("That statement line is already matched.")]
    StatementLineMatched,
    #[error("That ledger entry no longer exists.")]
    EntryNotFound,
    #[error("That ledger entry does not post to this bank account.")]
    EntryNotOnAccount,
    #[error("That ledger entry is in {entry_currency}, which does not match this bank account's currency ({bank_currency}).")]
    CurrencyMismatch {
        bank_currency: String,
        entry_currency: String,
    },
    /// One or more unresolved ledger entries on this bank account's ledger
    /// account carry a transaction currency other than the bank account's
    /// currency (or mix currencies on the bank line).
    #[error(
        "Cannot finalise while {} on this bank account's ledger account {} posted in a currency other than {bank_currency} ({}). Reverse or correct {} first.",
        if entry_numbers.len() == 1 { "1 ledger entry" } else { "ledger entries" },
        if entry_numbers.len() == 1 { "is" } else { "are" },
        entry_numbers_text(entry_numbers),
        if entry_numbers.len() == 1 { "it" } else { "them" },
    )]
    UnresolvedCurrencyMismatch {
        bank_currency: String,
        entry_numbers: Vec<i64>,
    },
    #[error("That ledger entry is already matched on this account.")]
    EntryMatched,
    /// The two sides of a match differ.
    #[error("The amounts differ: {statement_side} on the statement, {ledger_side} in the books.")]
    Unbalanced {
        statement_side: Money,
        ledger_side: Money,
    },
    #[error("The match no longer exists.")]
    MatchNotFound,
    #[error("That match is already unmatched.")]
    MatchNotStanding,
    /// A finalised reconciliation counted the match, which is kept for good.
    #[error("A finalised reconciliation counted that match, so it is kept.")]
    MatchFinalised,
    #[error("The reconciliation no longer exists.")]
    ReconciliationNotFound,
    #[error("The reconciliation is finalised and cannot change.")]
    ReconciliationFinalised,
    #[error("The reconciliation was abandoned.")]
    ReconciliationAbandoned,
    /// The finaliser opened the reconciliation, impersonated whoever did, or
    /// was impersonated by them, while the company separates duties.
    #[error(
        "Someone else must finalise this because the company requires separation of duties. For a one-person company, change the approval setting on Bookkeeping controls."
    )]
    SamePerson,
    /// A reconciliation is finalised only once its difference is zero.
    #[error(
        "The difference is {0}, not zero; match or post what is unmatched, or check the statement balance."
    )]
    Difference(Money),
    /// Statement lines through the end date are not in the books, and the
    /// finaliser gave no reason for finalising all the same.
    #[error(
        "{} not in the books. Say why to finalise without {}.",
        lines_text(*.0),
        if *.0 == 1 { "it" } else { "them" }
    )]
    LinesNotInBooks(usize),
    #[error("Choose whether the line is a charge or interest.")]
    InvalidKind,
    #[error("Set the bank account's charges account first.")]
    NoChargesAccount,
    #[error("Set the bank account's interest account first.")]
    NoInterestAccount,
    #[error("Money in cannot be posted as a bank charge.")]
    NotACharge,
    #[error("Money out cannot be posted as interest.")]
    NotInterest,
    /// The line already posted an entry, which the ledger holds as the
    /// line's: match the line to it instead.
    #[error("That statement line already posted an entry; match the line to it instead.")]
    StatementLinePosted,
    /// A reversal's reason is blank or over 500 characters.
    #[error("Give a reason of at most 500 characters.")]
    InvalidReason,
    #[error("That statement line is not matched.")]
    StatementLineNotMatched,
    /// The line's match is not the one that posted it.
    #[error("That statement line did not post the entry it is matched to.")]
    StatementLineNotPosted,
    /// A database or capture failure; never a refusal.
    #[error(transparent)]
    Failed(#[from] Error),
}

/// "1 statement line is" or "4 statement lines are".
fn lines_text(count: usize) -> String {
    if count == 1 {
        "1 statement line is".into()
    } else {
        format!("{count} statement lines are")
    }
}

/// "Entry 12" or "Entry 12, Entry 15 and 2 more".
fn entry_numbers_text(numbers: &[i64]) -> String {
    let shown: String = numbers
        .iter()
        .take(5)
        .map(|n| format!("Entry {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    if numbers.len() > 5 {
        format!("{shown} and {} more", numbers.len() - 5)
    } else {
        shown
    }
}

impl From<LedgerError> for ReconciliationError {
    fn from(error: LedgerError) -> Self {
        match error {
            LedgerError::Unauthorized => Self::Unauthorized,
            LedgerError::CompanyNotFound => Self::CompanyNotFound,
            LedgerError::CompanyArchived => Self::CompanyArchived,
            LedgerError::BookNotOpen => Self::BookNotOpen,
            LedgerError::SamePerson => Self::SamePerson,
            LedgerError::Failed(error) => Self::Failed(error),
            other => Self::Ledger(other),
        }
    }
}
impl From<AttachmentError> for ReconciliationError {
    fn from(error: AttachmentError) -> Self {
        match error {
            AttachmentError::Unauthorized => Self::Unauthorized,
            AttachmentError::CompanyNotFound => Self::CompanyNotFound,
            AttachmentError::CompanyArchived => Self::CompanyArchived,
            AttachmentError::Failed(error) => Self::Failed(error),
            other => Self::Attachment(other),
        }
    }
}

/// One refusal of a submitted value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldError {
    pub field: &'static str,
    pub message: String,
}
impl FieldError {
    pub(crate) fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}
