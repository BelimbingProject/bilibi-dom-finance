//! Pure-Rust OFX 1.x (SGML) and OFX 2.x (XML) bank statement parser.
//!
//! Reads `<STMTTRN>` records (`DTPOSTED`, `TRNAMT`, `NAME`, `MEMO`, `FITID`,
//! `REFNUM`, `CHECKNUM`), optional `<CURDEF>` currency validation, and
//! optional `<LEDGERBAL><BALAMT>` closing balance into [`import::Read`] lines.
use crate::{
    import::{Read, DESCRIPTION_LIMIT, MAX_LINES, REFERENCE_LIMIT},
    mapping::{self, Column, ImportMapping},
    LineError, ReconciliationError,
};
use bilibi_finance_ledger::{MinorUnits, Money, MoneyError};
use jiff::civil::Date;
use std::borrow::Cow;

/// Parsed OFX statement payload before ordering, fingerprinting, and DB checks.
pub(crate) struct ParsedOfx {
    pub(crate) lines: Vec<Read>,
    pub(crate) skipped: usize,
    pub(crate) closing_balance: Option<Money>,
    pub(crate) mapping: ImportMapping,
}

/// Canonical `ImportMapping` stored on OFX-imported statements so existing
/// readers (`statements::from_row`) deserialize them cleanly.
pub(crate) fn canonical_mapping() -> ImportMapping {
    ImportMapping {
        delimiter: ",".into(),
        header_rows: 1,
        date: Some(Column::Header("DTPOSTED".into())),
        date_format: "YYYYMMDD".into(),
        description: Some(Column::Header("NAME".into())),
        reference: Some(Column::Header("FITID".into())),
        amount: Some(Column::Header("TRNAMT".into())),
        amount_sign: "deposits_positive".into(),
        debit: None,
        credit: None,
        balance: None,
        decimal_separator: ".".into(),
    }
}

/// Returns true when bytes look like an OFX 1.x or 2.x statement.
pub(crate) fn looks_like_ofx(content: &[u8]) -> bool {
    let prefix = std::str::from_utf8(&content[..content.len().min(512)])
        .map(Cow::Borrowed)
        .unwrap_or_else(|_| Cow::Owned(decode_latin1(&content[..content.len().min(512)])));
    let upper = prefix
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_uppercase();
    upper.starts_with("OFXHEADER:")
        || upper.starts_with("<OFX")
        || upper.contains("<?OFX")
        || upper.contains("<OFX>")
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// Parses an OFX 1.x SGML or OFX 2.x XML bank statement in `account_currency`.
pub(crate) fn parse(
    content: &[u8],
    account_currency: &str,
    units: MinorUnits,
) -> Result<ParsedOfx, ReconciliationError> {
    let text: Cow<'_, str> = match std::str::from_utf8(content) {
        Ok(s) => Cow::Borrowed(s.strip_prefix('\u{feff}').unwrap_or(s)),
        Err(_) => Cow::Owned(decode_latin1(content)),
    };
    let upper = text.to_ascii_uppercase();
    let Some(ofx_start) = upper.find("<OFX") else {
        return Err(ReconciliationError::UnreadableFile(
            "OFX file is missing the <OFX> root section".into(),
        ));
    };
    let body = &text[ofx_start..];
    let body_upper = &upper[ofx_start..];

    if let Some(curdef) = extract_tag_value(body, body_upper, "CURDEF") {
        let cur = curdef.trim().to_ascii_uppercase();
        if !cur.is_empty() && cur != account_currency {
            return Err(ReconciliationError::CurrencyMismatch {
                bank_currency: account_currency.to_owned(),
                entry_currency: cur,
            });
        }
    }

    let closing_balance = extract_block(body, body_upper, "LEDGERBAL")
        .and_then(|(b, bu)| extract_tag_value(b, bu, "BALAMT"))
        .map(|raw| parse_ofx_money(raw, units, "LEDGERBAL/BALAMT"))
        .transpose()?;

    let mut lines = Vec::new();
    let mut errors = Vec::new();
    let mut skipped = 0;
    let mut pos = 0usize;
    let mut row = 0usize;

    while let Some(rel) = body_upper[pos..].find("<STMTTRN>") {
        let block_start = pos + rel + "<STMTTRN>".len();
        let next_close = body_upper[block_start..].find("</STMTTRN>");
        let next_open = body_upper[block_start..].find("<STMTTRN>");
        let block_end = match (next_close, next_open) {
            (Some(c), Some(o)) if c < o => block_start + c,
            (Some(c), None) => block_start + c,
            (_, Some(o)) => block_start + o,
            (None, None) => body.len(),
        };
        row += 1;
        if row > MAX_LINES {
            return Err(ReconciliationError::TooManyLines(MAX_LINES));
        }
        let chunk = &body[block_start..block_end];
        let chunk_upper = &body_upper[block_start..block_end];
        match parse_transaction(chunk, chunk_upper, row, units) {
            Ok(Some(line)) => lines.push(line),
            Ok(None) => skipped += 1,
            Err(err) => errors.push(err),
        }
        pos = block_end;
    }

    if !errors.is_empty() {
        return Err(ReconciliationError::InvalidLines(errors));
    }
    if lines.is_empty() {
        return Err(ReconciliationError::NoLines);
    }

    Ok(ParsedOfx {
        lines,
        skipped,
        closing_balance,
        mapping: canonical_mapping(),
    })
}

fn parse_transaction(
    chunk: &str,
    chunk_upper: &str,
    row: usize,
    units: MinorUnits,
) -> Result<Option<Read>, LineError> {
    let fail = |message: String| LineError { row, message };
    let dt_raw = extract_tag_value(chunk, chunk_upper, "DTPOSTED")
        .or_else(|| extract_tag_value(chunk, chunk_upper, "DTUSER"))
        .ok_or_else(|| fail("OFX transaction is missing DTPOSTED".into()))?;
    let date = parse_ofx_date(dt_raw)
        .ok_or_else(|| fail(format!("DTPOSTED {dt_raw:?} is not a valid OFX date")))?;

    let amt_raw = extract_tag_value(chunk, chunk_upper, "TRNAMT")
        .ok_or_else(|| fail("OFX transaction is missing TRNAMT".into()))?;
    let dec = mapping::parse_amount(Some(amt_raw), ".")
        .ok()
        .flatten()
        .ok_or_else(|| fail(format!("TRNAMT {amt_raw:?} is not a number")))?;
    let amount = Money::new(dec, units).map_err(|error| {
        fail(match error {
            MoneyError::TooLarge => "amount is too large".into(),
            _ => "amount has more decimal places than the bank account's currency".into(),
        })
    })?;
    if amount.is_zero() {
        return Ok(None);
    }

    let name = extract_tag_value(chunk, chunk_upper, "NAME")
        .map(unescape_xml)
        .unwrap_or_default();
    let memo = extract_tag_value(chunk, chunk_upper, "MEMO")
        .map(unescape_xml)
        .unwrap_or_default();
    let description_raw = match (name.trim(), memo.trim()) {
        ("", "") => extract_tag_value(chunk, chunk_upper, "TRNTYPE")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_default(),
        (n, "") => n.to_owned(),
        ("", m) => m.to_owned(),
        (n, m) if n.eq_ignore_ascii_case(m) => n.to_owned(),
        (n, m) => format!("{n} - {m}"),
    };
    if description_raw.trim().is_empty() {
        return Err(fail(
            "OFX transaction description (NAME/MEMO) is blank".into(),
        ));
    }
    let description: String = description_raw.chars().take(DESCRIPTION_LIMIT).collect();

    let reference = extract_tag_value(chunk, chunk_upper, "FITID")
        .or_else(|| extract_tag_value(chunk, chunk_upper, "REFNUM"))
        .or_else(|| extract_tag_value(chunk, chunk_upper, "CHECKNUM"))
        .map(unescape_xml)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(REFERENCE_LIMIT).collect::<String>());

    Ok(Some(Read {
        row,
        date,
        description,
        reference,
        amount,
        balance: None,
    }))
}

fn parse_ofx_money(
    raw: &str,
    units: MinorUnits,
    label: &str,
) -> Result<Money, ReconciliationError> {
    let dec = mapping::parse_amount(Some(raw), ".")
        .ok()
        .flatten()
        .ok_or_else(|| {
            ReconciliationError::UnreadableFile(format!("OFX {label} {raw:?} is not a number"))
        })?;
    Money::new(dec, units).map_err(|error| {
        ReconciliationError::UnreadableFile(match error {
            MoneyError::TooLarge => format!("OFX {label} is too large"),
            _ => format!("OFX {label} has more decimal places than the bank account's currency"),
        })
    })
}

/// Parses OFX dates (`YYYYMMDD` or `YYYYMMDDHHMMSS[.XXX][TZ]`).
fn parse_ofx_date(raw: &str) -> Option<Date> {
    let trimmed = raw.trim();
    if trimmed.len() < 8 || !trimmed.as_bytes()[..8].iter().all(u8::is_ascii_digit) {
        return None;
    }
    mapping::parse_date(&trimmed[..8], "YYYYMMDD")
}

fn extract_block<'a>(text: &'a str, upper: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = upper.find(&open)? + open.len();
    let end = upper[start..]
        .find(&close)
        .map_or(text.len(), |rel| start + rel);
    Some((&text[start..end], &upper[start..end]))
}

/// Extracts the value of an OFX leaf tag (works for both SGML unclosed tags
/// terminated by newline/`<` and XML `<TAG>value</TAG>`).
fn extract_tag_value<'a>(text: &'a str, upper: &'a str, tag: &str) -> Option<&'a str> {
    let needle = format!("<{tag}>");
    let pos = upper.find(&needle)? + needle.len();
    let rest = &text[pos..];
    let end = rest.find(['<', '\r', '\n']).unwrap_or(rest.len());
    let value = rest[..end].trim();
    (!value.is_empty()).then_some(value)
}

fn unescape_xml(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}
