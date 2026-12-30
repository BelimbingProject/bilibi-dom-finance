//! The source file and its reference, read the same way for every register.
use super::{refuse, Result};
use crate::{opening_csv, Book};
use jiff::civil::Date;
use serde_json::Value;

/// The largest combined source a register accepts: many staged batches.
pub const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;

/// The rows of a source file, blank rows dropped.
pub fn csv_rows(text: &str) -> Result<Vec<Vec<String>>> {
    opening_csv::parse_within(text.as_bytes(), ",", MAX_SOURCE_BYTES)
        .map_err(|e| refuse("csv", format!("cannot read CSV: {e:?}")))
}

pub(super) fn reference<'a>(input: &'a Value, field: &'static str) -> Result<&'a str> {
    let reference = trimmed(input, field);
    if reference.is_empty() || reference.chars().count() > 100 || reference.contains('\0') {
        return Err(refuse(
            field,
            "must contain 1 to 100 characters without null characters",
        ));
    }
    Ok(reference)
}

/// A register is kept in the book's currency; a foreign row names its own.
pub fn check_currency(input: &Value, book: &Book) -> Result<()> {
    if input["currency_code"] != book.currency_code {
        return Err(refuse("currency_code", "must match the book's currency"));
    }
    Ok(())
}

pub(super) fn trimmed<'a>(input: &'a Value, field: &str) -> &'a str {
    input[field].as_str().unwrap_or("").trim()
}

/// A register to reconcile: its reference and exact CSV, in the book's currency.
pub struct Source<'a> {
    pub reference: &'a str,
    pub csv: &'a str,
}

impl<'a> Source<'a> {
    pub fn read(input: &'a Value, book: &Book) -> Result<Self> {
        let reference = reference(input, "source_reference")?;
        let csv = input["csv"]
            .as_str()
            .ok_or_else(|| refuse("csv", "is required"))?;
        if csv.contains('\0') {
            return Err(refuse("csv", "must not contain null characters"));
        }
        check_currency(input, book)?;
        Ok(Self { reference, csv })
    }

    /// Whether `rows` rows (with the header) fit: 500 records directly, 10,000
    /// from staged batches.
    pub fn fits(&self, input: &Value, rows: usize) -> bool {
        (2..=10001).contains(&rows)
            && (input["staged"] == true || (rows <= 501 && self.csv.len() <= 131072))
    }
}

/// One batch of a register too long to send at once.
pub struct Batch<'a> {
    pub reference: &'a str,
    pub part: i64,
    pub count: i64,
    pub rows: Vec<Vec<String>>,
}

impl<'a> Batch<'a> {
    pub fn read(input: &'a Value) -> Result<Self> {
        let reference = reference(input, "source_reference")?;
        let part = input["part"]
            .as_i64()
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| refuse("part", "must be 1 to 200"))?;
        let count = input["part_count"]
            .as_i64()
            .filter(|n| (part..=200).contains(n))
            .ok_or_else(|| refuse("part_count", "must include this batch and be at most 200"))?;
        let csv = input["csv"]
            .as_str()
            .filter(|csv| csv.len() <= 131072 && !csv.contains('\0'))
            .ok_or_else(|| refuse("csv", "must fit within 128 KiB without null characters"))?;
        Ok(Self {
            reference,
            part,
            count,
            rows: csv_rows(csv)?,
        })
    }

    /// `header` says whether the first row is one the module accepts.
    pub fn check_rows(&self, header: bool) -> Result<()> {
        if !(2..=501).contains(&self.rows.len()) || !header {
            return Err(refuse(
                "csv",
                "requires the module's CSV header and 1 to 500 rows per batch",
            ));
        }
        Ok(())
    }
}

/// An open item's due date. A credit may leave it out and falls due on its own
/// date. Both dates are real source dates before Bilibi took over.
pub fn due_date(
    text: &str,
    is_credit: bool,
    date: Date,
    conversion: Date,
) -> std::result::Result<Date, &'static str> {
    let due: Date = if is_credit && text.is_empty() {
        date
    } else {
        text.parse().map_err(|_| "due_date must be YYYY-MM-DD")?
    };
    if date.year() < 1 || due.year() < 1 {
        return Err("document and due dates must be in year 0001 or later");
    }
    if date >= conversion || due < date {
        return Err(
            "document_date must precede conversion and due_date must not precede document_date",
        );
    }
    Ok(due)
}

#[cfg(test)]
mod tests {
    use super::due_date;
    use jiff::civil::date;

    #[test]
    fn only_a_credit_may_leave_its_due_date_out() {
        let (issued, conversion) = (date(2026, 5, 31), date(2026, 7, 1));
        assert_eq!(due_date("", true, issued, conversion), Ok(issued));
        assert!(due_date("", false, issued, conversion).is_err());
    }

    #[test]
    fn an_open_item_predates_conversion_and_falls_due_after_its_date() {
        let conversion = date(2026, 7, 1);
        let day_before = date(2026, 6, 30);
        assert_eq!(
            due_date("2026-09-30", false, day_before, conversion),
            Ok(date(2026, 9, 30))
        );
        assert!(due_date("2026-09-30", false, conversion, conversion).is_err());
        assert!(due_date("2026-06-29", false, day_before, conversion).is_err());
    }
}
