//! Pure-Rust text-based PDF bank statement reader.
//!
//! Validates PDF framing, refuses encrypted or image-only PDFs cleanly,
//! extracts text lines from uncompressed and `/FlateDecode` content streams
//! (bounded to prevent decompression bombs), splits lines into tabular rows,
//! and passes them through the bank account's [`ImportMapping`].
use crate::{
    import::{self, Read},
    mapping::{Column, ImportMapping},
    ReconciliationError,
};
use bilibi_finance_ledger::MinorUnits;
use flate2::read::ZlibDecoder;
use std::io::Read as _;

/// Maximum decompressed bytes per PDF stream (guards against zip bombs).
const MAX_STREAM_DECOMPRESSED: usize = 8 * 1024 * 1024;
/// Maximum total decompressed bytes across all streams in one PDF.
const MAX_TOTAL_DECOMPRESSED: usize = 16 * 1024 * 1024;

/// Returns true when bytes begin with a PDF signature.
pub(crate) fn looks_like_pdf(content: &[u8]) -> bool {
    content.starts_with(b"%PDF-")
}

/// Parses a text-based PDF bank statement through `mapping`.
pub(crate) fn parse(
    content: &[u8],
    mapping: &ImportMapping,
    units: MinorUnits,
) -> Result<(Vec<Read>, usize), ReconciliationError> {
    if !content.starts_with(b"%PDF-") || !contains_bytes(content, b"%%EOF") {
        return Err(ReconciliationError::UnreadableFile(
            "File is not a valid PDF document".into(),
        ));
    }
    if contains_bytes(content, b"/Encrypt") {
        return Err(ReconciliationError::UnreadableFile(
            "Encrypted PDF statements cannot be parsed; upload an unencrypted PDF, CSV, or OFX file, or pass structured rows".into(),
        ));
    }
    let lines = extract_text_lines(content)?;
    if lines.is_empty() {
        return Err(ReconciliationError::UnreadableFile(
            "PDF contains no extractable text (it may be a scanned image); extract the transactions into rows or upload a text-based PDF, CSV, or OFX file".into(),
        ));
    }

    let raw_rows: Vec<Vec<String>> = lines
        .iter()
        .filter(|line| !is_divider_line(line))
        .map(|line| split_pdf_line(line, &mapping.delimiter))
        .filter(|cells| !cells.iter().all(|c| c.trim().is_empty()))
        .collect();

    if raw_rows.is_empty() {
        return Err(ReconciliationError::NoLines);
    }

    // First try the mapping directly (honoring exact `header_rows`). If header
    // names are missing because the PDF starts with a document title/summary
    // before the transaction table, locate the table header row and drop
    // repeated continuation-page headers automatically.
    let direct = import::parse_table_rows(&raw_rows, mapping, units);
    if !matches!(direct, Err(ReconciliationError::MissingHeaders(_))) {
        return direct;
    }
    if let Some(table_rows) = locate_table_by_headers(&raw_rows, mapping) {
        let mut adjusted = mapping.clone();
        adjusted.header_rows = 1;
        return import::parse_table_rows(&table_rows, &adjusted, units);
    }
    direct
}

fn locate_table_by_headers(
    rows: &[Vec<String>],
    mapping: &ImportMapping,
) -> Option<Vec<Vec<String>>> {
    let header_idx = rows
        .iter()
        .position(|row| mapping.missing_headers(row).is_empty())?;
    let header = &rows[header_idx];
    let normalized_header: Vec<&str> = header.iter().map(|c| c.trim()).collect();
    let mut out = Vec::with_capacity(rows.len() - header_idx);
    out.push(header.clone());
    for row in &rows[header_idx + 1..] {
        let norm: Vec<&str> = row.iter().map(|c| c.trim()).collect();
        if norm == normalized_header {
            continue;
        }
        // Skip footer/summary lines that do not contain a parseable date in the
        // date column when columns are mapped by header.
        if let Some(Column::Header(_)) = &mapping.date {
            if let Some(date_cell) = ImportMapping::cell(row, header, mapping.date.as_ref()) {
                if date_cell.trim().is_empty() {
                    continue;
                }
            }
        }
        out.push(row.clone());
    }
    Some(out)
}

fn is_divider_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| matches!(c, '-' | '=' | '_' | '+' | '|' | ' '))
}

fn split_pdf_line(line: &str, delimiter: &str) -> Vec<String> {
    if !delimiter.is_empty() && delimiter != "," && line.contains(delimiter) {
        return line
            .split(delimiter)
            .map(|cell| cell.trim().to_owned())
            .collect();
    }
    if line.contains(" | ") {
        return line.split('|').map(|cell| cell.trim().to_owned()).collect();
    }
    if delimiter == "," && line.contains(',') && !line.contains("  ") {
        return line.split(',').map(|cell| cell.trim().to_owned()).collect();
    }
    // Fall back to splitting on 2+ consecutive spaces (common in PDF bank tables).
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut spaces = 0usize;
    for ch in line.trim().chars() {
        if ch == ' ' || ch == '\t' {
            spaces += 1;
        } else {
            if spaces >= 2 {
                cells.push(std::mem::take(&mut current));
            } else if spaces == 1 && !current.is_empty() {
                current.push(' ');
            }
            spaces = 0;
            current.push(ch);
        }
    }
    if !current.is_empty() {
        cells.push(current);
    }
    cells
}

fn extract_text_lines(content: &[u8]) -> Result<Vec<String>, ReconciliationError> {
    let mut lines = Vec::new();
    let mut total_decompressed = 0usize;
    let mut pos = 0usize;

    while let Some(stream_pos) = find_bytes(&content[pos..], b"stream") {
        let abs_stream = pos + stream_pos;
        let dict_start = abs_stream.saturating_sub(512);
        let dict_slice = &content[dict_start..abs_stream];
        let mut data_start = abs_stream + b"stream".len();
        if content.get(data_start) == Some(&b'\r') && content.get(data_start + 1) == Some(&b'\n') {
            data_start += 2;
        } else if content.get(data_start) == Some(&b'\n') || content.get(data_start) == Some(&b'\r')
        {
            data_start += 1;
        } else {
            pos = abs_stream + 6;
            continue;
        }
        let Some(end_rel) = find_bytes(&content[data_start..], b"endstream") else {
            break;
        };
        let mut data_end = data_start + end_rel;
        while data_end > data_start && matches!(content[data_end - 1], b'\n' | b'\r') {
            data_end -= 1;
        }
        let raw_stream = &content[data_start..data_end];
        let is_flate = contains_bytes(dict_slice, b"/FlateDecode");
        let is_image = contains_bytes(dict_slice, b"/Subtype /Image")
            || contains_bytes(dict_slice, b"/Subtype/Image");
        if !is_image {
            let decoded_owned;
            let stream_bytes: &[u8] = if is_flate {
                let remaining = MAX_TOTAL_DECOMPRESSED.saturating_sub(total_decompressed);
                let (bytes, consumed) = inflate_bounded(raw_stream, remaining)?;
                total_decompressed = total_decompressed.saturating_add(consumed);
                if total_decompressed > MAX_TOTAL_DECOMPRESSED {
                    return Err(ReconciliationError::UnreadableFile(
                        "PDF content streams exceed the 16 MiB decompressed size limit".into(),
                    ));
                }
                decoded_owned = bytes;
                &decoded_owned
            } else {
                raw_stream
            };
            parse_content_stream(stream_bytes, &mut lines);
        }
        pos = data_start + end_rel + b"endstream".len();
    }

    Ok(lines)
}

fn inflate_bounded(data: &[u8], remaining: usize) -> Result<(Vec<u8>, usize), ReconciliationError> {
    let cap = MAX_STREAM_DECOMPRESSED.min(remaining);
    let mut decoder = ZlibDecoder::new(data).take((cap + 1) as u64);
    let mut out = Vec::new();
    match decoder.read_to_end(&mut out) {
        Ok(_) if out.len() > MAX_STREAM_DECOMPRESSED => Err(ReconciliationError::UnreadableFile(
            "PDF stream exceeds the 8 MiB decompressed size limit".into(),
        )),
        Ok(_) if out.len() > remaining => Err(ReconciliationError::UnreadableFile(
            "PDF content streams exceed the 16 MiB decompressed size limit".into(),
        )),
        Ok(_) => {
            let consumed = out.len();
            Ok((out, consumed))
        }
        // Non-zlib or corrupt streams are skipped safely, while any bytes
        // decompressed before failure still count toward the total budget.
        Err(_) => {
            let consumed = out.len();
            if consumed > MAX_STREAM_DECOMPRESSED {
                return Err(ReconciliationError::UnreadableFile(
                    "PDF stream exceeds the 8 MiB decompressed size limit".into(),
                ));
            }
            if consumed > remaining {
                return Err(ReconciliationError::UnreadableFile(
                    "PDF content streams exceed the 16 MiB decompressed size limit".into(),
                ));
            }
            Ok((Vec::new(), consumed))
        }
    }
}

/// Extracts text lines from PDF content stream operators (`BT`/`ET`, `Tj`,
/// `TJ`, `'`, `"`, `Td`, `TD`, `Tm`, `T*`).
fn parse_content_stream(stream: &[u8], out: &mut Vec<String>) {
    let mut i = 0usize;
    let mut in_text = false;
    let mut current_line = String::new();
    let mut pending_strings: Vec<String> = Vec::new();
    let mut pending_nums: Vec<f64> = Vec::new();
    let mut last_y: Option<f64> = None;

    let flush_line = |line: &mut String, out: &mut Vec<String>| {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
        line.clear();
    };

    while i < stream.len() {
        let b = stream[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let (s, next) = read_literal_string(stream, i);
            if in_text {
                pending_strings.push(s);
            }
            i = next;
            continue;
        }
        if b == b'<' && stream.get(i + 1) != Some(&b'<') {
            let (s, next) = read_hex_string(stream, i);
            if in_text {
                pending_strings.push(s);
            }
            i = next;
            continue;
        }
        if b == b'[' {
            let (parts, next) = read_tj_array(stream, i);
            if in_text {
                pending_strings.push(parts);
            }
            i = next;
            continue;
        }
        if matches!(b, b'<' | b'>' | b']' | b'/' | b'{' | b'}') {
            i += 1;
            continue;
        }
        let start = i;
        while i < stream.len()
            && !stream[i].is_ascii_whitespace()
            && !matches!(
                stream[i],
                b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'/' | b'%'
            )
        {
            i += 1;
        }
        let token = &stream[start..i];
        if let Ok(tok_str) = std::str::from_utf8(token) {
            if let Ok(num) = tok_str.parse::<f64>() {
                if in_text {
                    pending_nums.push(num);
                }
                continue;
            }
            match tok_str {
                "BT" => {
                    in_text = true;
                    last_y = None;
                    pending_strings.clear();
                    pending_nums.clear();
                }
                "ET" => {
                    flush_line(&mut current_line, out);
                    in_text = false;
                    last_y = None;
                    pending_strings.clear();
                    pending_nums.clear();
                }
                "T*" => {
                    if in_text {
                        flush_line(&mut current_line, out);
                    }
                    pending_nums.clear();
                }
                "Td" | "TD" => {
                    if in_text && pending_nums.len() >= 2 {
                        let dy = pending_nums[pending_nums.len() - 1];
                        if dy.abs() > 0.5 && !current_line.is_empty() {
                            flush_line(&mut current_line, out);
                        } else if !current_line.is_empty() && !current_line.ends_with("  ") {
                            current_line.push_str("  ");
                        }
                    }
                    pending_nums.clear();
                }
                "Tm" => {
                    if in_text && pending_nums.len() >= 6 {
                        let y = pending_nums[pending_nums.len() - 1];
                        if let Some(prev_y) = last_y {
                            if (y - prev_y).abs() > 0.5 && !current_line.is_empty() {
                                flush_line(&mut current_line, out);
                            } else if !current_line.is_empty() && !current_line.ends_with("  ") {
                                current_line.push_str("  ");
                            }
                        }
                        last_y = Some(y);
                    }
                    pending_nums.clear();
                }
                "Tj" | "TJ" => {
                    if in_text {
                        for s in pending_strings.drain(..) {
                            current_line.push_str(&s);
                        }
                    }
                    pending_nums.clear();
                }
                "'" | "\"" => {
                    if in_text {
                        flush_line(&mut current_line, out);
                        for s in pending_strings.drain(..) {
                            current_line.push_str(&s);
                        }
                    }
                    pending_nums.clear();
                }
                _ => {
                    pending_strings.clear();
                    pending_nums.clear();
                }
            }
        }
    }
    flush_line(&mut current_line, out);
}

fn read_literal_string(data: &[u8], start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < data.len() && depth > 0 {
        match data[i] {
            b'\\' => {
                i += 1;
                if i >= data.len() {
                    break;
                }
                match data[i] {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' | b'f' => out.push(' '),
                    b'\\' => out.push('\\'),
                    b'(' => out.push('('),
                    b')' => out.push(')'),
                    b'\r' => {
                        if data.get(i + 1) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    b'\n' => {}
                    d @ b'0'..=b'7' => {
                        let mut val = u32::from(d - b'0');
                        for _ in 0..2 {
                            if let Some(&next) = data.get(i + 1) {
                                if (b'0'..=b'7').contains(&next) {
                                    i += 1;
                                    val = val * 8 + u32::from(next - b'0');
                                    continue;
                                }
                            }
                            break;
                        }
                        if let Some(ch) = char::from_u32(val & 0xff) {
                            out.push(ch);
                        }
                    }
                    other => out.push(char::from(other)),
                }
                i += 1;
            }
            b'(' => {
                depth += 1;
                out.push('(');
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(')');
                }
                i += 1;
            }
            other => {
                out.push(char::from(other));
                i += 1;
            }
        }
    }
    (out, i)
}

fn read_hex_string(data: &[u8], start: usize) -> (String, usize) {
    let mut i = start + 1;
    let mut hex = Vec::new();
    while i < data.len() && data[i] != b'>' {
        if data[i].is_ascii_hexdigit() {
            hex.push(data[i]);
        }
        i += 1;
    }
    if i < data.len() {
        i += 1;
    }
    let mut bytes = Vec::with_capacity(hex.len().div_ceil(2));
    for chunk in hex.chunks(2) {
        let hi = hex_val(chunk[0]);
        let lo = chunk.get(1).map_or(0, |&b| hex_val(b));
        bytes.push((hi << 4) | lo);
    }
    let text = if bytes.starts_with(&[0xfe, 0xff]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[hi, lo]| u16::from_be_bytes([hi, lo]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        bytes.into_iter().map(char::from).collect()
    };
    (text, i)
}

fn hex_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn read_tj_array(data: &[u8], start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut i = start + 1;
    while i < data.len() && data[i] != b']' {
        match data[i] {
            b'(' => {
                let (s, next) = read_literal_string(data, i);
                out.push_str(&s);
                i = next;
            }
            b'<' if data.get(i + 1) != Some(&b'<') => {
                let (s, next) = read_hex_string(data, i);
                out.push_str(&s);
                i = next;
            }
            b'-' | b'0'..=b'9' | b'.' => {
                let num_start = i;
                i += 1;
                while i < data.len()
                    && (data[i].is_ascii_digit() || data[i] == b'.' || data[i] == b'-')
                {
                    i += 1;
                }
                if let Ok(s) = std::str::from_utf8(&data[num_start..i]) {
                    if let Ok(kern) = s.parse::<f64>() {
                        if kern < -180.0 && !out.ends_with(' ') {
                            out.push(' ');
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    if i < data.len() {
        i += 1;
    }
    (out, i)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    find_bytes(haystack, needle).is_some()
}
