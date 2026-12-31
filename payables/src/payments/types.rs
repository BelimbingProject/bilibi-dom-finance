//! Payables payment request, posted payment and query record types.
use crate::as_text;
use bilibi_finance_ledger::Money;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct AllocationInput {
    pub document_id: i64,
    pub amount: Money,
}
#[derive(Clone, Debug, Serialize)]
pub struct Allocation {
    pub line_number: i32,
    pub document_id: i64,
    pub amount: Money,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_booking_amount: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_settlement_amount: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realized_fx_gain_loss: Option<Money>,
}
#[derive(Clone, Debug)]
pub struct NewPayment {
    pub payment_date: Date,
    pub vendor_id: Option<i64>,
    pub supplier_key: Option<String>,
    pub paid_from_account_id: i64,
    /// Optional settlement exchange rate (`1 payment_currency = rate book`).
    /// When omitted on foreign-currency payments, resolved from Ledger's `spot`
    /// rate on or before `payment_date`.
    pub exchange_rate: Option<Decimal>,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub allocations: Vec<AllocationInput>,
    /// Paid already, outside a bank payment file (cheque, cash, online
    /// banking, a direct expense): its payment never joins a payment batch.
    pub already_paid: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct PaymentRequest {
    pub id: i64,
    pub vendor_id: Option<i64>,
    pub request_number: i64,
    #[serde(serialize_with = "as_text")]
    pub payment_date: Date,
    pub party_key: String,
    pub party_name: String,
    pub party_code: String,
    pub paid_from_account_id: i64,
    pub amount: Money,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub functional_amount: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub allocations: Vec<Allocation>,
    pub already_paid: bool,
    pub needs_paid_review: bool,
    pub bank_review_resolved: bool,
    pub submitted_by_user_id: i64,
    pub submitted_by_impersonator_id: Option<i64>,
    pub submitted_at: String,
    pub status: String,
    pub decision: Option<PaymentDecision>,
}
#[derive(Clone, Debug, Serialize)]
pub struct PaymentDecision {
    pub event: String,
    pub reason: Option<String>,
    pub payment_id: Option<i64>,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub occurred_at: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Payment {
    pub id: i64,
    /// The request that posted this payment or, for a reversal, its original.
    pub request_id: i64,
    pub vendor_id: Option<i64>,
    pub payment_number: i64,
    #[serde(serialize_with = "as_text")]
    pub payment_date: Date,
    pub party_key: String,
    pub party_name: String,
    pub party_code: String,
    pub paid_from_account_id: i64,
    pub amount: Money,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub functional_amount: Money,
    pub realized_fx_gain_loss: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub reverses_payment_id: Option<i64>,
    pub reversed_by_payment_id: Option<i64>,
    pub entry_id: i64,
    pub entry_number: i64,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    pub posted_at: String,
    pub allocations: Vec<Allocation>,
}
/// Oldest first by request number, `after` being the last number seen. With
/// `newest_first` the order is reversed and `after` is the last (lowest)
/// number seen, so the next page holds the lower ones; no `after` starts at
/// the newest.
#[derive(Clone, Debug, Default)]
pub struct PaymentRequestQuery {
    pub status: Option<String>,
    pub after: Option<i64>,
    pub limit: Option<i64>,
    pub newest_first: bool,
}
/// Oldest first by `(payment_date, id)`, `after` being the last pair seen.
/// With `newest_first` the order is reversed and `after` is the last (lowest)
/// pair seen; no `after` starts at the newest.
#[derive(Clone, Debug, Default)]
pub struct PaymentQuery {
    pub party_key: Option<String>,
    pub document_id: Option<i64>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub after: Option<(Date, i64)>,
    pub limit: Option<i64>,
    pub newest_first: bool,
}
/// One page of payment requests, newest first, by page number and size.
#[derive(Clone, Debug)]
pub struct PaymentRequestPageQuery {
    pub status: Option<String>,
    /// Case-insensitive literal search in the supplier's name and code, the
    /// reference and the request number (up to 255 characters).
    pub search: String,
    pub page: i64,
    pub page_size: i64,
}
impl Default for PaymentRequestPageQuery {
    fn default() -> Self {
        Self {
            status: None,
            search: String::new(),
            page: 1,
            page_size: 25,
        }
    }
}
/// One request the list's status and search match, with what a selection of
/// it adds up to.
#[derive(Clone, Debug)]
pub struct PaymentRequestMatch {
    pub id: i64,
    pub amount: Money,
    pub currency_code: String,
}
#[derive(Clone, Debug)]
pub struct PaymentRequestPage {
    pub requests: Vec<PaymentRequest>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}
