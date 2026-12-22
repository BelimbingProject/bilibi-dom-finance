//! Who reads a bank account number in full: a person in their own browser
//! session, and nobody else.
//!
//! An operation contract answers the pages and the agent doors alike, so the
//! handler passes what it answers through here: [`mask_for`] for a read or a
//! review, which depends on who asks, and [`mask`] for a committed write,
//! whose answer the Platform keeps for the agent that prepared it. Everyone
//! else (an AI agent over `/mcp` or `/api/v1`, a queued job, a tenant script)
//! reads the last four characters. Fence a review before masking it, so two
//! numbers with the same ending never pass for each other.

use bilibi_tenancy::{Channel, Scope};
use serde_json::Value;

/// What every partial value starts with (`bilibi_authz::fields::partial`).
const HIDDEN: &str = "••••";
/// The fewest digits in free text that read as an account number.
const FREE_TEXT_DIGITS: usize = 6;

/// Masks every bank account number in `value` unless `scope` is a person's
/// own browser session.
pub fn mask_for(scope: &Scope, value: &mut Value) {
    let person = scope.channel() == Channel::Web
        && scope.agent().is_none()
        && scope.actor().principal().is_none();
    if !person {
        mask(value);
    }
}

/// Masks every bank account number in `value`, at any depth: a
/// `bank_account_number` field, and the numbers inside free `bank_details`.
pub fn mask(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(mask),
        Value::Object(fields) => {
            for (key, field) in fields {
                match field {
                    Value::String(text) if key == "bank_account_number" => {
                        *text = bilibi_authz::fields::partial("identifier", text);
                    }
                    Value::String(text) if key == "bank_details" => *text = mask_text(text),
                    field => mask(field),
                }
            }
        }
        _ => {}
    }
}

/// Whether a person or agent sent a masked value back as if it were the
/// number. Refuse it: saving it would lose the real one.
pub fn is_masked(value: &str) -> bool {
    value.contains(HIDDEN)
}

/// Keeps the words of a free text and masks its long numbers, with or without
/// spaces, dots or dashes between the digits.
fn mask_text(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut shown = String::with_capacity(text.len());
    let mut at = 0;
    while at < characters.len() {
        if !characters[at].is_numeric() {
            shown.push(characters[at]);
            at += 1;
            continue;
        }
        let mut end = at;
        let mut digits = String::new();
        for (index, character) in characters.iter().enumerate().skip(at) {
            if character.is_numeric() {
                digits.push(*character);
                end = index + 1;
            } else if !matches!(character, ' ' | '\u{a0}' | '.' | '-') {
                break;
            }
        }
        if digits.chars().count() < FREE_TEXT_DIGITS {
            shown.extend(&characters[at..end]);
        } else {
            shown.push_str(&bilibi_authz::fields::partial("identifier", &digits));
        }
        at = end;
    }
    shown
}
