//! The `finance_ledger_entries` and `finance_ledger_entry_lines` rows (Bilimbi
//! `Ledger.Entry` and `Ledger.Line` with the facade's `entry_changeset`,
//! account and owner rules). A posted entry never changes, so there is only
//! validation, insertion and reading here; the facade authorizes and holds
//! the company lock, and these run inside it.
use crate::{
    dimensions::{self, TaggedLine},
    line_currency::{self, CurrencyPolicy},
    periods, AccountType, Book, Entry, EntryLine, EntryOwner, EntryQuery, FieldError, LedgerError,
    MinorUnits, Money, NewEntry, NewLine,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Result};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::{GenericClient, Row};

const DESCRIPTION_LIMIT: usize = 500;
const REFERENCE_LIMIT: usize = 100;
const OWNER_LIMIT: usize = 100;
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

const ENTRY_COLUMNS: &str = "id,entry_number,entry_date::text AS entry_date,description,reference,\
     currency_code,reverses_entry_id,owner_module,owner_record,posted_by_user_id,\
     posted_by_impersonator_id,to_char(posted_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS posted_at,\
     copied";
const LINE_COLUMNS: &str = "entry_id,line_number,account_id,debit,credit,\
     transaction_currency_code,exchange_rate,transaction_debit,transaction_credit,description";

/// Latest dated posting, including backdated entries but not year-end closing
/// entries and their reversals, for the report's opening month.
pub(crate) async fn latest_date(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> Result<Option<String>> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT max(e.entry_date)::text FROM finance_ledger_entries e \
                 WHERE e.tenant_id=$1 AND e.company_id=$2 AND ({not_closing})",
                not_closing = periods::NOT_CLOSING
            ),
            &[&tenant, &company],
        )
        .await?
        .and_then(|row| row.get(0)))
}

pub(crate) async fn latest_account_entry_number(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    account: i64,
    through: Date,
) -> Result<i64> {
    Ok(client
        .query_one(
            "SELECT COALESCE(max(e.entry_number),0)::bigint FROM finance_ledger_entries e \
             WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.entry_date <= $4::text::date \
               AND EXISTS (SELECT 1 FROM finance_ledger_entry_lines l \
                 WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.entry_id=e.id AND l.account_id=$3)",
            &[&tenant, &company, &account, &through.to_string()],
        )
        .await?
        .get(0))
}

/// A new entry's values after trimming and checking, ready to insert.
#[derive(serde::Serialize)]
pub(crate) struct ValidEntry {
    #[serde(serialize_with = "crate::as_text")]
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
    owner: Option<EntryOwner>,
    reverses_entry_id: Option<i64>,
    pub copied: bool,
    pub lines: Vec<ValidLine>,
}

/// Which inactive accounts a new entry may name.
#[derive(Clone, Copy)]
pub(crate) enum Inactive<'a> {
    /// Only these (the settlement exception of [`crate::PostOptions`]).
    Listed(&'a [i64]),
    /// Any: a reversal or a year-end closing entry.
    Any,
}

impl ValidEntry {
    /// Builds a valid owned entry directly from validated lines (used for
    /// system-summarised postings such as inventory cost batches).
    pub(crate) fn new_owned(
        entry_date: Date,
        description: String,
        reference: Option<String>,
        owner: EntryOwner,
        lines: Vec<ValidLine>,
    ) -> Self {
        Self {
            entry_date,
            description,
            reference,
            owner: Some(owner),
            reverses_entry_id: None,
            copied: false,
            lines,
        }
    }

    /// Marks the entry as the reversal of `original`, carrying its owner.
    pub(crate) fn reversing(mut self, original: &Entry) -> Self {
        self.reverses_entry_id = Some(original.id);
        self.owner = original.owner.clone();
        self
    }
}

/// The mirror image of `original`: each line's debit becomes a credit and
/// the other way round, preserving transaction currency, exchange rate,
/// swapped transaction amounts and description.
pub(crate) fn mirror(original: &Entry, entry_date: Date, description: String) -> NewEntry {
    NewEntry {
        entry_date,
        description,
        reference: None,
        lines: original
            .lines
            .iter()
            .map(|line| NewLine {
                account_id: line.account_id,
                debit: line.credit,
                credit: line.debit,
                description: line.description.clone(),
                transaction_currency_code: Some(line.transaction_currency_code.clone()),
                exchange_rate: Some(line.exchange_rate),
                transaction_debit: Some(line.transaction_credit.amount()),
                transaction_credit: Some(line.transaction_debit.amount()),
                dimensions: dimensions::tags_of(&line.dimensions),
            })
            .collect(),
    }
}
#[derive(serde::Serialize)]
pub(crate) struct ValidLine {
    pub account_id: i64,
    pub debit: Money,
    pub credit: Money,
    pub transaction_currency_code: String,
    #[serde(serialize_with = "crate::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub transaction_debit: Money,
    pub transaction_credit: Money,
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<crate::LineDimensionTag>,
}

/// The shape `post_entry`'s `owner` option must have: a module's descriptor
/// id (`finance/receivables`) and a record of its own as a kind and a
/// positive integer (`payment:17`), each at most 100 characters.
pub(crate) fn owner_valid(owner: &EntryOwner) -> bool {
    let name = |part: &str| {
        part.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    let module = owner.module.split_once('/');
    let record = owner.record.split_once(':');
    owner.module.chars().count() <= OWNER_LIMIT
        && owner.record.chars().count() <= OWNER_LIMIT
        && module.is_some_and(|(container, module)| name(container) && name(module))
        && record.is_some_and(|(kind, id)| {
            name(kind)
                && !id.starts_with('0')
                && !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_digit())
        })
}

/// `Entry.changeset/2`, `Line.changeset/3` and the facade's balance,
/// currency, account and open-period rules, in one pass: every refusal comes
/// back, not only the first. The owner's record must also have no original
/// entry yet.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn validate(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    book: &Book,
    new: &NewEntry,
    owner: Option<&EntryOwner>,
    inactive: Inactive<'_>,
    policy: CurrencyPolicy,
    enforce_dimensions: bool,
) -> Result<std::result::Result<ValidEntry, Vec<FieldError>>> {
    let refusal = periods::date_refusal(client, scope.tenant(), company_id, new.entry_date).await?;
    validate_values(
        client,
        scope,
        company_id,
        book,
        new,
        owner,
        inactive,
        policy,
        refusal,
        enforce_dimensions,
    )
    .await
}

/// A read-only projection of reopening this year's final period. No other
/// date or state may use this path; actual posting still checks the database.
pub(crate) async fn validate_reopening(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    book: &Book,
    new: &NewEntry,
    year: &crate::FiscalYear,
) -> Result<std::result::Result<ValidEntry, Vec<FieldError>>> {
    if year.status != crate::YearStatus::Closed
        || year.end_date != new.entry_date
        || !year
            .periods
            .last()
            .is_some_and(|p| p.status == crate::PeriodStatus::Closed)
    {
        return Err(bilibi_database::Error::Conflict);
    }
    validate_values(
        client,
        scope,
        company_id,
        book,
        new,
        None,
        Inactive::Any,
        CurrencyPolicy::AllowWithdrawn,
        None,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn validate_values(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    book: &Book,
    new: &NewEntry,
    owner: Option<&EntryOwner>,
    inactive: Inactive<'_>,
    policy: CurrencyPolicy,
    date_refusal: Option<String>,
    enforce_dimensions: bool,
) -> Result<std::result::Result<ValidEntry, Vec<FieldError>>> {
    let tenant = scope.tenant();
    let units = book.minor_units;
    let mut errors = Vec::new();
    if let Some(message) = date_refusal {
        errors.push(FieldError::new("entry_date", message));
    }
    let description = new.description.trim().to_owned();
    if description.is_empty() {
        errors.push(FieldError::new("description", "can't be blank"));
    } else if description.chars().count() > DESCRIPTION_LIMIT {
        errors.push(FieldError::new(
            "description",
            format!("should be at most {DESCRIPTION_LIMIT} character(s)"),
        ));
    }
    let reference = new
        .reference
        .as_deref()
        .map(str::trim)
        .filter(|reference| !reference.is_empty())
        .map(str::to_owned);
    if reference
        .as_ref()
        .is_some_and(|reference| reference.chars().count() > REFERENCE_LIMIT)
    {
        errors.push(FieldError::new(
            "reference",
            format!("should be at most {REFERENCE_LIMIT} character(s)"),
        ));
    }

    let mut lines = Vec::new();
    let mut line_errors = false;
    for (index, line) in new.lines.iter().enumerate() {
        let number = index + 1;
        let before = errors.len();
        let (debit, credit) = (line.debit, line.credit);
        check_sides(debit, credit, units, number, &mut errors);
        let currency_fields =
            line_currency::validate_line(client, scope, book, line, number, policy, &mut errors)
                .await?;
        let line_description = line
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        if line_description
            .as_ref()
            .is_some_and(|text| text.chars().count() > DESCRIPTION_LIMIT)
        {
            errors.push(
                FieldError::new(
                    "description",
                    format!("should be at most {DESCRIPTION_LIMIT} character(s)"),
                )
                .on_line(number),
            );
        }
        line_errors |= errors.len() > before;
        lines.push(ValidLine {
            account_id: line.account_id,
            debit,
            credit,
            transaction_currency_code: currency_fields.transaction_currency_code,
            exchange_rate: currency_fields.exchange_rate,
            transaction_debit: currency_fields.transaction_debit,
            transaction_credit: currency_fields.transaction_credit,
            description: line_description,
            dimensions: line.dimensions.clone(),
        });
    }
    let sides: Vec<(Money, Money)> = lines.iter().map(|l| (l.debit, l.credit)).collect();
    check_balance(&sides, line_errors, &mut errors);

    // Every line names an account of this company, never an account group; a
    // new posting also needs it active, except the accounts the settlement
    // exception lists. The company lock serializes this with deactivation.
    let ids: Vec<i64> = lines
        .iter()
        .map(|line| line.account_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let rows = client
        .query(
            "SELECT id,active,is_group,code,account_type FROM finance_ledger_accounts WHERE tenant_id=$1 AND company_id=$2 AND id = ANY($3)",
            &[&tenant, &company_id, &ids],
        )
        .await?;
    let mut accounts: BTreeMap<i64, (bool, bool, String, AccountType)> = BTreeMap::new();
    for row in &rows {
        let kind =
            AccountType::parse(row.get("account_type")).ok_or(bilibi_database::Error::Internal)?;
        accounts.insert(
            row.get("id"),
            (
                row.get("active"),
                row.get("is_group"),
                row.get("code"),
                kind,
            ),
        );
    }
    for (index, line) in lines.iter().enumerate() {
        match accounts.get(&line.account_id) {
            None => errors.push(
                FieldError::new("account_id", "is not an account of this company")
                    .on_line(index + 1),
            ),
            Some((_, true, _, _)) => errors.push(
                FieldError::new("account_id", "is an account group and takes no postings")
                    .on_line(index + 1),
            ),
            Some((false, _, _, _)) if matches!(inactive, Inactive::Listed(ids) if !ids.contains(&line.account_id)) => {
                errors.push(FieldError::new("account_id", "is inactive").on_line(index + 1))
            }
            Some(_) => {}
        }
    }
    if enforce_dimensions {
        let tagged: Vec<TaggedLine<'_>> = lines
            .iter()
            .filter_map(|line| {
                let (_, _, code, kind) = accounts.get(&line.account_id)?;
                Some(TaggedLine {
                    account_code: code.as_str(),
                    account_type: *kind,
                    tags: &line.dimensions,
                })
            })
            .collect();
        // A missing account is already refused above. Check the lines that name one.
        if tagged.len() == lines.len() {
            errors.extend(
                dimensions::enforce_line_dimensions(client, tenant, company_id, &tagged).await?,
            );
        }
    }

    if let Some(owner) = owner {
        let taken = client
            .query_opt(
                "SELECT 1 FROM finance_ledger_entries WHERE company_id=$1 AND owner_module=$2 \
                 AND owner_record=$3 AND reverses_entry_id IS NULL",
                &[&company_id, &owner.module, &owner.record],
            )
            .await?;
        if taken.is_some() {
            errors.push(FieldError::new("owner_record", "already has an entry"));
        }
    }

    Ok(if errors.is_empty() {
        Ok(ValidEntry {
            entry_date: new.entry_date,
            description,
            reference,
            owner: owner.cloned(),
            reverses_entry_id: None,
            copied: false,
            lines,
        })
    } else {
        Err(errors)
    })
}

/// Each line has one positive side, no finer than the book's minor units.
fn check_sides(
    debit: Money,
    credit: Money,
    units: MinorUnits,
    number: usize,
    errors: &mut Vec<FieldError>,
) {
    for (field, amount) in [("debit", debit), ("credit", credit)] {
        if amount.amount().is_sign_negative() && !amount.is_zero() {
            errors
                .push(FieldError::new(field, "must be greater than or equal to 0").on_line(number));
        } else if Money::new(amount.amount(), units).is_err() {
            errors.push(
                FieldError::new(field, format!("has more than {units} decimal places"))
                    .on_line(number),
            );
        }
    }
    if debit.is_positive() == credit.is_positive() {
        errors.push(
            FieldError::new("debit", "a line has either a debit or a credit").on_line(number),
        );
    }
}

/// An entry has two lines or more whose debits equal their credits. The totals
/// wait while a line is itself refused.
fn check_balance(sides: &[(Money, Money)], line_errors: bool, errors: &mut Vec<FieldError>) {
    if sides.len() < 2 {
        errors.push(FieldError::new("lines", "needs at least two lines"));
    } else if !line_errors {
        let debits: Money = sides.iter().map(|side| side.0).sum();
        let credits: Money = sides.iter().map(|side| side.1).sum();
        if debits != credits {
            errors.push(FieldError::new(
                "lines",
                "debits and credits do not balance",
            ));
        }
    }
}

/// A row written by [`insert`], for the audit capture.
pub(crate) struct Inserted {
    pub entry: Entry,
    pub entry_json: Value,
    pub lines: Vec<(i64, Value)>,
    pub dimension_changes: Vec<Change>,
}

/// Whether [`insert_lines`] writes entry lines or journal lines.
pub(crate) enum LineTarget {
    Entry,
    Journal,
}

/// Lines at which a transaction's own new rows are analyzed before it reads
/// them again (see [`insert_lines`]).
const BULK_LINES: usize = 1_000;

/// Inserts every line of an entry or journal in one round trip and its
/// dimension tags in one round trip, returning `(line_id, audit_json)` pairs
/// and dimension `Change` records.
pub(crate) async fn insert_lines(
    client: &(impl GenericClient + Sync),
    target: LineTarget,
    tenant: i64,
    company_id: i64,
    parent_id: i64,
    valid_lines: &[ValidLine],
) -> Result<(Vec<(i64, Value)>, Vec<Change>)> {
    if valid_lines.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let (table, parent_column) = match target {
        LineTarget::Entry => ("finance_ledger_entry_lines", "entry_id"),
        LineTarget::Journal => ("finance_ledger_journal_lines", "journal_id"),
    };
    let count = valid_lines.len();
    let mut line_numbers = Vec::with_capacity(count);
    let mut account_ids = Vec::with_capacity(count);
    let mut debits = Vec::with_capacity(count);
    let mut credits = Vec::with_capacity(count);
    let mut txn_currencies = Vec::with_capacity(count);
    let mut exchange_rates = Vec::with_capacity(count);
    let mut txn_debits = Vec::with_capacity(count);
    let mut txn_credits = Vec::with_capacity(count);
    let mut descriptions = Vec::with_capacity(count);
    for (index, line) in valid_lines.iter().enumerate() {
        line_numbers.push(i32::try_from(index + 1).unwrap_or(i32::MAX));
        account_ids.push(line.account_id);
        debits.push(line.debit.amount());
        credits.push(line.credit.amount());
        txn_currencies.push(line.transaction_currency_code.clone());
        exchange_rates.push(line.exchange_rate);
        txn_debits.push(line.transaction_debit.amount());
        txn_credits.push(line.transaction_credit.amount());
        descriptions.push(line.description.clone());
    }
    let rows = client
        .query(
            &format!(
                "INSERT INTO {table}(tenant_id,company_id,{parent_column},line_number,account_id,\
                 debit,credit,transaction_currency_code,exchange_rate,transaction_debit,transaction_credit,description) \
                 SELECT $1,$2,$3,t.line_number,t.account_id,t.debit,t.credit,\
                        t.txn_currency,t.exchange_rate,t.txn_debit,t.txn_credit,t.description \
                 FROM UNNEST($4::int4[],$5::bigint[],$6::numeric[],$7::numeric[],$8::text[],$9::numeric[],$10::numeric[],$11::numeric[],$12::text[]) \
                   AS t(line_number,account_id,debit,credit,txn_currency,exchange_rate,txn_debit,txn_credit,description) \
                 ORDER BY t.line_number \
                 RETURNING id, line_number"
            ),
            &[
                &tenant,
                &company_id,
                &parent_id,
                &line_numbers,
                &account_ids,
                &debits,
                &credits,
                &txn_currencies,
                &exchange_rates,
                &txn_debits,
                &txn_credits,
                &descriptions,
            ],
        )
        .await?;
    let mut lines = Vec::with_capacity(rows.len());
    let mut tagged = Vec::with_capacity(rows.len());
    for row in rows {
        let line_id: i64 = row.get(0);
        let number: i32 = row.get(1);
        let at = usize::try_from(number - 1).map_err(|_| bilibi_database::Error::Internal)?;
        let line = &valid_lines[at];
        tagged.push((line_id, line.dimensions.as_slice()));
        lines.push((
            line_id,
            json!({
                parent_column: parent_id, "line_number": number, "account_id": line.account_id,
                "debit": line.debit.amount().to_string(), "credit": line.credit.amount().to_string(),
                "transaction_currency_code": line.transaction_currency_code,
                "exchange_rate": line.exchange_rate.normalize().to_string(),
                "transaction_debit": line.transaction_debit.amount().to_string(),
                "transaction_credit": line.transaction_credit.amount().to_string(),
                "description": line.description,
            }),
        ));
    }
    let dimension_changes = match target {
        LineTarget::Entry => {
            dimensions::insert_entry_lines(client, tenant, company_id, &tagged).await?
        }
        LineTarget::Journal => {
            dimensions::insert_journal_lines(client, tenant, company_id, &tagged).await?
        }
    };
    if count >= BULK_LINES {
        // Rows written in this transaction have no statistics yet, so
        // PostgreSQL plans every later read of them as if there were one row
        // (a nested loop over thousands of lines took minutes). Gathering
        // them once keeps the rest of the transaction's reads indexed.
        let tags = match target {
            LineTarget::Entry => "finance_ledger_entry_line_dimensions",
            LineTarget::Journal => "finance_ledger_journal_line_dimensions",
        };
        client
            .execute(&format!("ANALYZE {table}, {tags}"), &[])
            .await?;
    }
    Ok((lines, dimension_changes))
}

/// Inserts the entry and its lines; the database numbers and stamps the entry,
/// so what comes back is what PostgreSQL stored.
pub(crate) async fn insert(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    currency_code: &str,
    actor: i64,
    impersonator: Option<i64>,
    entry: &ValidEntry,
) -> Result<Inserted> {
    let (owner_module, owner_record) = match &entry.owner {
        Some(owner) => (Some(owner.module.as_str()), Some(owner.record.as_str())),
        None => (None, None),
    };
    let date = entry.entry_date.to_string();
    let row = client
        .query_one(
            "INSERT INTO finance_ledger_entries(tenant_id,company_id,entry_number,entry_date,description,\
             reference,currency_code,owner_module,owner_record,posted_by_user_id,posted_by_impersonator_id,posted_at,\
             reverses_entry_id,copied) \
             VALUES($1,$2,0,$3::text::date,$4,$5,$6,$7,$8,$9,$10,now() AT TIME ZONE 'UTC',$11,$12) RETURNING id",
            &[
                &tenant,
                &company_id,
                &date,
                &entry.description,
                &entry.reference,
                &currency_code,
                &owner_module,
                &owner_record,
                &actor,
                &impersonator,
                &entry.reverses_entry_id,
                &entry.copied,
            ],
        )
        .await?;
    let entry_id: i64 = row.get(0);
    let (lines, dimension_changes) = insert_lines(
        client,
        LineTarget::Entry,
        tenant,
        company_id,
        entry_id,
        &entry.lines,
    )
    .await?;
    let stored = find(client, tenant, company_id, entry_id)
        .await?
        .ok_or(bilibi_database::Error::Internal)?;
    let entry_json = to_json(&stored);
    Ok(Inserted {
        entry: stored,
        entry_json,
        lines,
        dimension_changes,
    })
}

/// One entry of the company with its lines.
pub(crate) async fn find(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    entry_id: i64,
) -> Result<Option<Entry>> {
    let rows = client
        .query(
            &format!("SELECT {ENTRY_COLUMNS} FROM finance_ledger_entries WHERE tenant_id=$1 AND company_id=$2 AND id=$3"),
            &[&tenant, &company_id, &entry_id],
        )
        .await?;
    Ok(hydrate(client, tenant, company_id, rows).await?.pop())
}

/// Entries by date then id, as [`EntryQuery`] bounds them.
pub(crate) async fn list(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &EntryQuery,
) -> std::result::Result<Vec<Entry>, LedgerError> {
    list_filtered(client, tenant, company_id, query, &[]).await
}

/// [`list`], keeping only entries with a line (on the query's account, when
/// it names one) that satisfies every dimension filter.
pub(crate) async fn list_filtered(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &EntryQuery,
    filters: &[crate::dimensions::ResolvedSlice],
) -> std::result::Result<Vec<Entry>, LedgerError> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    let invalid = |id: i64| id < 1;
    if !(1..=MAX_LIMIT).contains(&limit)
        || query.account_id.is_some_and(invalid)
        || query.after.is_some_and(|(_, id)| invalid(id))
        || query.through_entry_number.is_some_and(|number| number < 0)
    {
        return Err(LedgerError::InvalidOption);
    }
    let (from, to) = (
        query.from.map(|d| d.to_string()),
        query.to.map(|d| d.to_string()),
    );
    let (after_date, after_id) = match query.after {
        Some((date, id)) => (Some(date.to_string()), Some(id)),
        None => (None, None),
    };
    // The lines' (company_id, account_id) index finds the account's entries.
    let rows = client
        .query(
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM finance_ledger_entries e \
                 WHERE e.tenant_id=$1 AND e.company_id=$2 \
                 AND ($3::text IS NULL OR e.entry_date >= $3::text::date) \
                 AND ($4::text IS NULL OR e.entry_date <= $4::text::date) \
                 AND ($5::bigint IS NULL OR e.entry_number <= $5) \
                 AND ($6::bigint IS NULL OR e.id IN (SELECT entry_id FROM finance_ledger_entry_lines \
                      WHERE company_id=$2 AND account_id=$6)) \
                 AND ($7::text IS NULL OR e.entry_date > $7::text::date \
                      OR (e.entry_date = $7::text::date AND e.id > $8)) \
                 AND (NOT $10 OR ({not_closing})){slice} \
                 ORDER BY e.entry_date, e.id LIMIT $9",
                not_closing = periods::NOT_CLOSING,
                slice = if filters.is_empty() {
                    String::new()
                } else {
                    format!(
                        " AND EXISTS (SELECT 1 FROM finance_ledger_entry_lines l \
                         WHERE l.entry_id = e.id AND l.company_id = $2 \
                         AND ($6::bigint IS NULL OR l.account_id = $6){})",
                        crate::dimensions::ResolvedSlice::sql(filters)
                    )
                },
            ),
            &[
                &tenant,
                &company_id,
                &from,
                &to,
                &query.through_entry_number,
                &query.account_id,
                &after_date,
                &after_id,
                &i64::from(limit),
                &query.exclude_closing,
            ],
        )
        .await?;
    Ok(hydrate(client, tenant, company_id, rows).await?)
}

/// Adds each entry's lines and the entry that reversed it, if any.
async fn hydrate(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rows: Vec<Row>,
) -> Result<Vec<Entry>> {
    let ids: Vec<i64> = rows.iter().map(|row| row.get("id")).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut lines: BTreeMap<i64, Vec<EntryLine>> = BTreeMap::new();
    for row in client
        .query(
            &format!("SELECT {LINE_COLUMNS} FROM finance_ledger_entry_lines WHERE tenant_id=$1 AND entry_id = ANY($2) ORDER BY entry_id, line_number"),
            &[&tenant, &ids],
        )
        .await?
    {
        lines.entry(row.get("entry_id")).or_default().push(EntryLine {
            line_number: row.get("line_number"),
            account_id: row.get("account_id"),
            debit: Money::stored(row.get::<_, Decimal>("debit")),
            credit: Money::stored(row.get::<_, Decimal>("credit")),
            transaction_currency_code: row.get("transaction_currency_code"),
            exchange_rate: row.get::<_, Decimal>("exchange_rate").normalize(),
            transaction_debit: Money::stored(row.get::<_, Decimal>("transaction_debit")),
            transaction_credit: Money::stored(row.get::<_, Decimal>("transaction_credit")),
            description: row.get("description"),
            dimensions: Vec::new(),
        });
    }
    let assignments = dimensions::entry_line_dimensions(client, tenant, &ids).await?;
    for (entry_id, entry_lines) in &mut lines {
        for line in entry_lines.iter_mut() {
            if let Some(found) = assignments.get(&(*entry_id, line.line_number)) {
                line.dimensions = found.clone();
            }
        }
    }
    let reversals: BTreeMap<i64, i64> = client
        .query(
            "SELECT reverses_entry_id,id FROM finance_ledger_entries WHERE tenant_id=$1 AND company_id=$2 AND reverses_entry_id = ANY($3)",
            &[&tenant, &company_id, &ids],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    Ok(rows
        .iter()
        .map(|row| {
            let id: i64 = row.get("id");
            let owner = match (
                row.get::<_, Option<String>>("owner_module"),
                row.get::<_, Option<String>>("owner_record"),
            ) {
                (Some(module), Some(record)) => Some(EntryOwner { module, record }),
                _ => None,
            };
            Entry {
                id,
                entry_number: row.get("entry_number"),
                entry_date: row
                    .get::<_, String>("entry_date")
                    .parse()
                    .unwrap_or(Date::ZERO),
                description: row.get("description"),
                reference: row.get("reference"),
                currency_code: row.get("currency_code"),
                reverses_entry_id: row.get("reverses_entry_id"),
                owner,
                posted_by_user_id: row.get("posted_by_user_id"),
                posted_by_impersonator_id: row.get("posted_by_impersonator_id"),
                posted_at: row
                    .get::<_, String>("posted_at")
                    .parse()
                    .unwrap_or(Timestamp::UNIX_EPOCH),
                reversed_by_entry_id: reversals.get(&id).copied(),
                copied: row.get("copied"),
                lines: lines.remove(&id).unwrap_or_default(),
            }
        })
        .collect())
}

pub(crate) fn to_json(entry: &Entry) -> Value {
    json!({
        "entry_number": entry.entry_number,
        "entry_date": entry.entry_date.to_string(),
        "description": entry.description,
        "reference": entry.reference,
        "currency_code": entry.currency_code,
        "reverses_entry_id": entry.reverses_entry_id,
        "owner_module": entry.owner.as_ref().map(|o| &o.module),
        "owner_record": entry.owner.as_ref().map(|o| &o.record),
        "posted_by_user_id": entry.posted_by_user_id,
        "posted_by_impersonator_id": entry.posted_by_impersonator_id,
        "posted_at": entry.posted_at.to_string(),
        "copied": entry.copied,
    })
}

mod settlements;

#[cfg(test)]
mod tests {
    use super::*;

    fn amount(text: &str) -> Money {
        Money::new(text.parse().unwrap(), MinorUnits(4)).unwrap()
    }

    fn refused(sides: &[(Money, Money)]) -> Vec<String> {
        let mut errors = Vec::new();
        check_balance(sides, false, &mut errors);
        errors.into_iter().map(|error| error.message).collect()
    }

    #[test]
    fn an_entry_balances_to_the_smallest_unit() {
        let debit = |text| (amount(text), Money::ZERO);
        let credit = |text| (Money::ZERO, amount(text));
        assert!(refused(&[debit("0.10"), debit("0.20"), credit("0.30")]).is_empty());
        assert_eq!(
            refused(&[debit("100.00"), credit("99.99")]),
            ["debits and credits do not balance"]
        );
        assert_eq!(refused(&[debit("1")]), ["needs at least two lines"]);
    }

    #[test]
    fn a_line_has_one_positive_side_in_the_books_places() {
        for (debit, credit, fine) in [
            ("1.25", "0", true),
            ("0", "1.25", true),
            ("1.25", "1.25", false),
            ("0", "0", false),
            ("-1.25", "0", false),
            ("1.255", "0", false),
        ] {
            let mut errors = Vec::new();
            let cents = MinorUnits(2);
            check_sides(amount(debit), amount(credit), cents, 1, &mut errors);
            assert_eq!(errors.is_empty(), fine, "{debit} and {credit}");
        }
    }
}
