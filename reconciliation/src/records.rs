use crate::as_text;
use crate::*;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

/// A row of the file the import mapping cannot read: its 1-based number among
/// the file's non-blank rows, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LineError {
    pub row: usize,
    pub message: String,
}

/// A line of the file the bank account already holds: the file's row, the
/// line's number in this import, and the statement and line that hold it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DuplicateLine {
    pub row: usize,
    pub line_number: i32,
    pub statement_number: i64,
    pub statement_line_number: i32,
}

/// One bank account, as the facade shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankAccount {
    pub id: i64,
    pub name: String,
    /// The active asset account of the ledger it is mapped to, for good.
    pub ledger_account_id: i64,
    /// ISO 4217 currency code of this bank account (matches Core Currency).
    pub currency_code: String,
    /// ISO 4217 functional currency code of the company's book.
    pub book_currency_code: String,
    /// The expense account bank charges post to.
    pub charges_account_id: Option<i64>,
    /// The income account interest posts to.
    pub interest_account_id: Option<i64>,
    /// How many days a suggested match's dates may differ by, 0 to 90.
    pub match_window_days: i32,
    /// How its bank's export is read; `None` until the first import maps the
    /// columns ([`Reconciliation::import_statement_mapped`]).
    pub import_mapping: Option<ImportMapping>,
    pub active: bool,
}
impl BankAccount {
    /// Whether this bank account is denominated in a currency other than the
    /// company's book currency.
    pub fn is_foreign(&self) -> bool {
        self.currency_code != self.book_currency_code
    }
}

/// A bank account with statement lines still to match.
#[derive(Clone, Debug, Serialize)]
pub struct UnmatchedStatementCount {
    pub bank_account_id: i64,
    pub name: String,
    pub count: i64,
}

/// What adds a bank account: a `name` of at most 200 characters, the
/// `ledger_account_id` (an active asset account of the company no other bank
/// account maps), optional `currency_code` (active Core Currency, defaulting
/// to the company's book currency), the `import_mapping` (see
/// [`ImportMapping::parse`]; `null` maps the columns on the first import), and
/// optionally a `charges_account_id` (an expense account),
/// an `interest_account_id` (an income account), `match_window_days` (0 to 90,
/// 5 when absent), `active` (true when absent) and a `reason` for the change
/// log.
#[derive(Clone, Debug)]
pub struct NewBankAccount {
    pub name: String,
    pub ledger_account_id: i64,
    pub currency_code: Option<String>,
    pub import_mapping: Value,
    pub charges_account_id: Option<i64>,
    pub interest_account_id: Option<i64>,
    pub match_window_days: Option<i32>,
    pub active: Option<bool>,
    pub reason: Option<String>,
}

/// What changes on a bank account: each `Some` replaces the field;
/// `charges_account_id: Some(None)` removes the counter account. The ledger
/// account never changes, and `currency_code` cannot change once statements,
/// reconciliations, opening bridges, or ledger postings exist.
#[derive(Clone, Debug, Default)]
pub struct BankAccountEdit {
    pub name: Option<String>,
    pub currency_code: Option<String>,
    pub charges_account_id: Option<Option<i64>>,
    pub interest_account_id: Option<Option<i64>>,
    pub match_window_days: Option<i32>,
    pub import_mapping: Option<Value>,
    pub active: Option<bool>,
    pub reason: Option<String>,
}

/// One field of a bank account having been set or changed: the values before
/// (none for a new account) and after as text, who, why, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BankAccountChange {
    pub id: i64,
    pub field: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub reason: Option<String>,
    pub changed_by_user_id: i64,
    pub changed_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub changed_at: Timestamp,
}

/// An imported statement: the file's name and SHA-256, the mapping it was
/// read through, its dates and balances (when the file has a running balance
/// column), and who imported it when. [`Reconciliation::get_statement`] also
/// returns its lines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Statement {
    pub id: i64,
    pub bank_account_id: i64,
    pub statement_number: i64,
    pub currency_code: String,
    pub file_name: String,
    pub file_sha256: String,
    pub import_mapping: ImportMapping,
    pub line_count: i32,
    #[serde(serialize_with = "as_text")]
    pub start_date: Date,
    #[serde(serialize_with = "as_text")]
    pub end_date: Date,
    pub opening_balance: Option<Money>,
    pub closing_balance: Option<Money>,
    pub imported_by_user_id: i64,
    pub imported_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub imported_at: Timestamp,
    /// In line order; empty in a list.
    pub lines: Vec<StatementLine>,
}

/// One line of a statement. `amount` is signed from the account holder's
/// side: money in positive and money out negative, which is the sign of a
/// debit less a credit on the asset account it is matched against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementLine {
    pub id: i64,
    pub statement_id: i64,
    pub bank_account_id: i64,
    pub line_number: i32,
    #[serde(serialize_with = "as_text")]
    pub line_date: Date,
    pub description: String,
    pub reference: Option<String>,
    pub amount: Money,
    pub running_balance: Option<Money>,
}

/// What [`Reconciliation::import_statement`] recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportedStatement {
    pub statement: Statement,
    /// Rows whose amount was zero, which are not lines.
    pub skipped_count: usize,
}

/// `limit` (1 to 500, 100 when absent) and `after`, the last id already read.
#[derive(Clone, Debug, Default)]
pub struct PageOptions {
    pub limit: Option<i64>,
    pub after: Option<i64>,
}
impl PageOptions {
    /// The page this asks for, or `InvalidOption`.
    pub(crate) fn resolve(&self) -> Result<(i64, i64)> {
        let limit = self.limit.unwrap_or(100);
        let after = self.after.unwrap_or(0);
        if (1..=500).contains(&limit) && after >= 0 && (self.after.is_none() || after >= 1) {
            Ok((limit, after))
        } else {
            Err(ReconciliationError::InvalidOption)
        }
    }
}

/// A statement line with its statement's number, as the matching and
/// reconciliation reads list it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementLineItem {
    #[serde(flatten)]
    pub line: StatementLine,
    pub statement_number: i64,
}

/// One entry's side of a bank account's ledger account: its debits less its
/// credits there (the sign of a statement line's amount), with its number,
/// date, description and reference. A match keeps these as they were when
/// it was made, which never changes, because a posted entry never does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerItem {
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(serialize_with = "as_text")]
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
    /// Amount in the bank account's currency (transaction debits less credits).
    pub amount: Money,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "currency::as_decimal_text")]
    pub exchange_rate: Decimal,
    /// Equivalent amount in the company's functional (book) currency.
    pub functional_amount: Money,
}

/// One outstanding source item already included in the opening ledger entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpeningItem {
    pub id: i64,
    pub bridge_id: i64,
    pub source_id: String,
    #[serde(serialize_with = "as_text")]
    pub item_date: Date,
    #[serde(serialize_with = "as_text")]
    pub conversion_date: Date,
    pub description: String,
    pub amount: Money,
    #[serde(serialize_with = "currency::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub functional_amount: Money,
}

/// A ledger entry on a bank account's ledger account that carries one or more
/// lines in a transaction currency other than the bank account's currency
/// (including mixed-currency entries). Such entries cannot be matched and
/// block reconciliation finalisation until reversed or corrected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyMismatchItem {
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(serialize_with = "as_text")]
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
    /// Distinct transaction currencies posted to this bank account's ledger
    /// account in this entry, in sorted order.
    pub currencies: Vec<String>,
    /// Net functional-currency impact (debits less credits) of this entry on
    /// the bank account's ledger account.
    pub functional_amount: Money,
}

/// What stands unmatched on a bank account, from
/// [`Reconciliation::unmatched_items`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unmatched {
    /// Statement lines with no standing match, by date, statement and line.
    pub lines: Vec<StatementLineItem>,
    /// Entries on the ledger account with no standing match, by date and id.
    pub entries: Vec<LedgerItem>,
    /// Source items included in the opening balance but not yet cleared.
    pub opening_items: Vec<OpeningItem>,
    /// Unresolved entries on the ledger account with lines in another
    /// transaction currency (including mixed-currency entries), which cannot
    /// be matched and block reconciliation finalisation until reversed.
    pub currency_mismatches: Vec<CurrencyMismatchItem>,
    /// A statement line's id to the one entry suggested for it. The same
    /// reference and amount inside the match window, when that entry is the
    /// only one, then the same amount inside the window. Each entry is
    /// suggested once.
    pub suggestions: BTreeMap<i64, LedgerItem>,
    /// A statement line's id to the entries that sum to it. A line is in
    /// `suggestions` or here, never both. Nothing is matched until
    /// [`crate::Reconciliation::record_match`].
    pub group_suggestions: BTreeMap<i64, Vec<LedgerItem>>,
}

/// What [`Reconciliation::record_match`] matches: statement lines of the
/// bank account and entries on its ledger account, one or many on each side,
/// with an optional `note` (at most 500 characters).
#[derive(Clone, Debug, Default)]
pub struct NewMatch {
    pub statement_line_ids: Vec<i64>,
    pub entry_ids: Vec<i64>,
    pub note: Option<String>,
}

/// Whether a match stands: `unmatched` once its `unmatched` event is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchStatus {
    Matched,
    Unmatched,
}

/// A match's `matched` event, recorded with it, or its `unmatched` event,
/// with the reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MatchEvent {
    pub event_number: i64,
    pub action: String,
    pub reason: Option<String>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub recorded_at: Timestamp,
}

/// A match: its statement lines, its entries as they were matched (by entry
/// number), any opening items, and its events. The database numbers it per
/// company.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Match {
    pub id: i64,
    pub bank_account_id: i64,
    pub match_number: i64,
    pub note: Option<String>,
    pub matched_by_user_id: i64,
    pub matched_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub matched_at: Timestamp,
    pub status: MatchStatus,
    pub statement_line_ids: Vec<i64>,
    pub entries: Vec<LedgerItem>,
    pub opening_items: Vec<OpeningItem>,
    pub events: Vec<MatchEvent>,
}

impl Match {
    pub(crate) fn amounts(&self) -> (Decimal, Decimal) {
        let amount = self
            .entries
            .iter()
            .map(|entry| entry.amount.amount())
            .chain(self.opening_items.iter().map(|item| item.amount.amount()))
            .sum();
        let functional_amount = self
            .entries
            .iter()
            .map(|entry| entry.functional_amount.amount())
            .chain(
                self.opening_items
                    .iter()
                    .map(|item| item.functional_amount.amount()),
            )
            .sum();
        (amount, functional_amount)
    }
}

/// The boundaries a reconciliation's figures are read at, each the latest when
/// `None` (0 or more): how a finalised reconciliation's figures reproduce.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pins {
    pub through_entry_number: Option<i64>,
    pub through_statement_number: Option<i64>,
    pub through_match_event_number: Option<i64>,
    pub through_opening_id: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ActivityBoundary {
    pub through_entry_number: i64,
    pub through_statement_number: i64,
    pub through_match_event_number: i64,
}

/// What opens (or previews) a reconciliation: the statement's `end_date` and
/// the `statement_balance` it shows that day, in decimal notation no finer
/// than the book's currency.
#[derive(Clone, Debug, Default)]
pub struct NewReconciliation {
    pub end_date: Option<Date>,
    pub statement_balance: String,
}

/// What explains a reconciliation's difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// On the statement, not in the books.
    StatementLine,
    /// In the books, not on the statement.
    Entry,
    /// Matched, but cleared after the end date on one side.
    Timing,
    /// An outstanding source item already included in the opening entry.
    OpeningItem,
}
impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StatementLine => "statement_line",
            Self::Entry => "entry",
            Self::Timing => "timing",
            Self::OpeningItem => "opening_item",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::StatementLine,
            Self::Entry,
            Self::Timing,
            Self::OpeningItem,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == value)
    }
}

/// One item of a reconciliation: the statement line, entry, opening item or
/// match (`timing`) it is about, dated, described and signed as the difference
/// counts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciliationItem {
    pub kind: ItemKind,
    pub statement_line_id: Option<i64>,
    pub entry_id: Option<i64>,
    pub match_id: Option<i64>,
    pub opening_item_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub item_date: Date,
    pub description: String,
    pub reference: Option<String>,
    /// Amount in the bank account's currency.
    pub amount: Money,
    /// Equivalent functional-currency amount for posted entries and opening items.
    pub functional_amount: Option<Money>,
}

/// A reconciliation's figures: the book balance through the end date (in the
/// bank account's currency alongside its functional-currency GL balance), the
/// difference (zero once explained), the bank and book currencies, the entry,
/// statement, match-event and opening-bridge boundaries they were read at,
/// and the items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Figures {
    pub book_balance: Money,
    pub functional_book_balance: Money,
    pub difference: Money,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub book_currency_code: String,
    pub book_minor_units: MinorUnits,
    pub through_entry_number: i64,
    pub through_statement_number: i64,
    pub through_match_event_number: i64,
    pub through_opening_id: i64,
    pub items: Vec<ReconciliationItem>,
    /// Unresolved entries on the bank's ledger account carrying a transaction
    /// currency other than `currency_code` (always empty on finalised
    /// reconciliations).
    pub currency_mismatches: Vec<CurrencyMismatchItem>,
}

impl Figures {
    /// How many statement lines through the end date are not in the books:
    /// they explain the difference, so it can be zero while they wait, and a
    /// finalisation must say why they are left.
    pub fn lines_not_in_books(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.kind == ItemKind::StatementLine)
            .count()
    }
}

/// The figures a reconciliation of a bank account would show, from
/// [`Reconciliation::preview_reconciliation`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReconciliationPreview {
    pub bank_account_id: i64,
    #[serde(serialize_with = "as_text")]
    pub end_date: Date,
    pub statement_balance: Money,
    #[serde(flatten)]
    pub figures: Figures,
}

/// A reconciliation's status, its closing event's (open with none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReconciliationStatus {
    Open,
    Finalised,
    Abandoned,
}
impl ReconciliationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Finalised => "finalised",
            Self::Abandoned => "abandoned",
        }
    }
}

/// One event of a reconciliation: `opened`; `finalised`, with the figures
/// and the numbers they were read at; or `abandoned`, with the reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciliationEvent {
    pub event_number: i64,
    pub action: String,
    pub reason: Option<String>,
    pub book_balance: Option<Money>,
    pub functional_book_balance: Option<Money>,
    pub difference: Option<Money>,
    pub through_entry_number: Option<i64>,
    pub through_statement_number: Option<i64>,
    pub through_match_event_number: Option<i64>,
    pub through_opening_id: Option<i64>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub recorded_at: Timestamp,
}

/// A reconciliation of a bank account as of a statement end date, with its
/// status and events. `figures` is set by
/// [`Reconciliation::get_reconciliation`] (read now while open, the stored
/// snapshot once finalised, none once abandoned) and by finalising; a list
/// leaves it out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankReconciliation {
    pub id: i64,
    pub bank_account_id: i64,
    pub reconciliation_number: i64,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "as_text")]
    pub end_date: Date,
    pub statement_balance: Money,
    pub opened_by_user_id: i64,
    pub opened_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub opened_at: Timestamp,
    pub status: ReconciliationStatus,
    pub events: Vec<ReconciliationEvent>,
    pub figures: Option<Figures>,
}

/// What posts a statement line: `kind`, one of [`POSTING_KINDS`]
/// (`charge`, money out against the bank account's charges account, or
/// `interest`, money in against its interest account), an optional entry
/// `description` (the line's when blank), and an optional positive
/// `exchange_rate` (`1 bank_currency = rate book_currency`; defaults to the
/// Ledger's effective `spot` rate for foreign-currency accounts, or `1` for
/// book-currency accounts).
#[derive(Clone, Debug, Default)]
pub struct PostLine {
    pub kind: String,
    pub description: Option<String>,
    pub exchange_rate: Option<Decimal>,
}

/// What [`Reconciliation::post_statement_line`] recorded: the entry and the
/// match of the line to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PostedStatementLine {
    pub entry: Entry,
    #[serde(rename = "match")]
    pub posted_match: Match,
}

/// What reverses a statement line's posting: the needed `reason` (at most
/// 500 characters) and the reversal's `entry_date` (today, UTC, when none).
#[derive(Clone, Debug, Default)]
pub struct ReverseLine {
    pub reason: Option<String>,
    pub entry_date: Option<Date>,
}

/// What [`Reconciliation::reverse_statement_line`] recorded: the reversal
/// and the match, now unmatched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReversedStatementLine {
    pub reversal: Entry,
    #[serde(rename = "match")]
    pub unmatched_match: Match,
}

/// The choices an import mapping is built from.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct MappingChoices {
    pub delimiters: &'static [&'static str],
    pub date_formats: &'static [&'static str],
    pub amount_signs: &'static [&'static str],
    pub decimal_separators: &'static [&'static str],
}

/// The facade, resolved from the registry as [`SERVICE`].
pub struct Reconciliation {
    pub(crate) ledger: Arc<Ledger>,
    pub(crate) attachments: Arc<Attachments>,
    pub(crate) currencies: Arc<Currencies>,
}
