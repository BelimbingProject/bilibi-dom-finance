//! Plain facade answers, mirroring Bilimbi Receivables record views.
use crate::{ReceivableError, Result};
use bilibi_finance_ledger::{LineDimensionTag, ListRequest, MinorUnits, Money};
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setup {
    #[serde(default)]
    pub id: i64,
    pub invoice_layout: InvoiceLayout,
    pub company_id: i64,
    pub receivable_account_id: i64,
    pub income_account_id: i64,
    #[serde(default)]
    pub cash_discount_account_id: Option<i64>,
    #[serde(default)]
    pub realized_fx_gain_account_id: Option<i64>,
    #[serde(default)]
    pub realized_fx_loss_account_id: Option<i64>,
    #[serde(default)]
    pub customer_deposit_account_id: Option<i64>,
    pub counter_cash_account_id: Option<i64>,
    pub counter_card_account_id: Option<i64>,
    pub counter_qr_account_id: Option<i64>,
    #[serde(default)]
    pub auto_issue_delivery_invoices: bool,
    pub default_tax_code_id: Option<i64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupChange {
    pub id: i64,
    pub field: String,
    pub old_value: Option<i64>,
    pub new_value: i64,
    pub changed_by_user_id: i64,
    pub changed_by_impersonator_id: Option<i64>,
    /// Database-stamped UTC, microsecond precision.
    pub changed_at: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Series {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub kind: String,
    pub prefix: String,
    pub number_width: i16,
    pub active: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxCode {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub rate: Decimal,
    pub account_id: i64,
    pub active: bool,
}
/// Finance terms and availability, permanently linked to a Core Company or
/// Person. Code/name are authorized Core read facts, never stored by Finance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Customer {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub party: bilibi_finance_ledger::PartyFacts,
    pub payment_terms_days: i32,
    pub default_tax_code_id: Option<i64>,
    #[serde(default)]
    pub cash_discount_term_id: Option<i64>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentLine {
    pub line_number: i32,
    pub description: String,
    pub quantity: Decimal,
    pub unit_price: Decimal,
    #[serde(default)]
    pub price_includes_tax: bool,
    #[serde(deserialize_with = "money")]
    pub amount: Money,
    pub account_id: i64,
    pub tax_code_id: Option<i64>,
    pub tax_rate: Option<Decimal>,
    #[serde(deserialize_with = "money")]
    pub tax_amount: Money,
    /// The product tariff (HS) code, empty when the line carries none.
    #[serde(default)]
    pub tariff_code: String,
    /// Active dimension values chosen for this line. Empty when it has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<LineDimensionTag>,
}

pub(crate) fn same_dimensions(left: &[LineDimensionTag], right: &[LineDimensionTag]) -> bool {
    if left == right {
        return true;
    }
    if left.len() != right.len() {
        return false;
    }
    let sorted = |tags: &[LineDimensionTag]| {
        let mut pairs: Vec<_> = tags
            .iter()
            .map(|tag| (tag.dimension_id, tag.value_id))
            .collect();
        pairs.sort_unstable();
        pairs
    };
    sorted(left) == sorted(right)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxLine {
    #[serde(default)]
    pub id: i64,
    pub tax_code_id: i64,
    pub tax_code: String,
    pub tax_rate: Decimal,
    #[serde(deserialize_with = "money")]
    pub taxable_amount: Money,
    #[serde(deserialize_with = "money")]
    pub tax_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_taxable_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_tax_amount: Money,
    pub account_id: i64,
    /// The tariff code the tax lines of this code were grouped under.
    #[serde(default)]
    pub tariff_code: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    #[serde(default)]
    pub sales_order: Option<crate::SalesOrder>,
    #[serde(default)]
    pub sales_delivery: Option<crate::SalesDelivery>,
    #[serde(default)]
    pub sales_return: Option<crate::SalesReturn>,
    /// What this document takes part of, and what the others took: a draft
    /// credit note's invoice, a draft delivery invoice's sales order, or an
    /// issued invoice as its next credit note finds it. Only `document.get`
    /// reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_of: Option<crate::Whole>,
    #[serde(default)]
    pub settlements: Vec<serde_json::Value>,
    #[serde(default)]
    pub opening: Option<serde_json::Value>,
    pub id: i64,
    pub kind: String,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub source_id: Option<i64>,
    pub status: String,
    pub series_id: i64,
    pub customer_id: i64,
    #[serde(default)]
    pub cash_discount_term_id: Option<i64>,
    pub credited_document_id: Option<i64>,
    pub receivable_account_id: Option<i64>,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub exchange_rate: Option<Decimal>,
    pub rate_type: Option<String>,
    pub issue_date: Option<String>,
    pub due_date: Option<String>,
    pub description: Option<String>,
    #[serde(deserialize_with = "money")]
    pub subtotal: Money,
    #[serde(deserialize_with = "money")]
    pub tax_total: Money,
    #[serde(deserialize_with = "money")]
    pub total: Money,
    #[serde(deserialize_with = "money")]
    pub functional_subtotal: Money,
    #[serde(deserialize_with = "money")]
    pub functional_tax_total: Money,
    #[serde(deserialize_with = "money")]
    pub functional_total: Money,
    #[serde(deserialize_with = "optional_money")]
    pub functional_settled_amount: Option<Money>,
    #[serde(deserialize_with = "money")]
    pub realized_fx_gain_loss: Money,
    #[serde(deserialize_with = "optional_money")]
    pub outstanding: Option<Money>,
    #[serde(deserialize_with = "optional_money")]
    pub functional_outstanding: Option<Money>,
    pub document_number: Option<i64>,
    pub document_reference: Option<String>,
    /// Frozen party code captured at issue; `None` on drafts and discarded
    /// drafts (resolve live customer facts via `customer_id`).
    pub party_code: Option<String>,
    /// Frozen party name captured at issue; `None` on drafts and discarded
    /// drafts (resolve live customer facts via `customer_id`).
    pub party_name: Option<String>,
    pub party_tax_identifier: Option<String>,
    pub party_registration_identifier: Option<String>,
    pub party_email: Option<String>,
    pub party_phone: Option<String>,
    pub party_line1: Option<String>,
    pub party_line2: Option<String>,
    pub party_line3: Option<String>,
    pub party_locality: Option<String>,
    pub party_postcode: Option<String>,
    pub party_admin1_code: Option<String>,
    pub party_country_iso: Option<String>,
    #[serde(default, skip_serializing)]
    pub(crate) print_facts: Option<crate::print_snapshot::PrintSnapshot>,
    pub ledger_entry_id: Option<i64>,
    pub ledger_entry_number: Option<i64>,
    pub issued_by_user_id: Option<i64>,
    pub issued_by_impersonator_id: Option<i64>,
    pub issued_at: Option<String>,
    pub discarded_by_user_id: Option<i64>,
    pub discarded_at: Option<String>,
    pub lines: Vec<DocumentLine>,
    pub tax_lines: Vec<TaxLine>,
    #[serde(default)]
    pub write_offs: Vec<crate::WriteOff>,
    #[serde(default)]
    pub contra_settlements: Vec<crate::ContraSettlement>,
    /// Present only on issue: `queued`, `none`, or `error: unauthorized`
    /// when the issuer cannot view the source (issuance still succeeds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_refresh: Option<String>,
    /// Its fiscal document (e-invoice) and how to start one, on the contract
    /// reads only (`document.get`); absent when there is nothing to say.
    #[serde(default, skip_serializing_if = "crate::Fiscal::is_empty")]
    pub fiscal: crate::Fiscal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DocumentPageRow {
    #[serde(default)]
    pub sales_order: Option<crate::SalesOrder>,
    #[serde(default)]
    pub sales_delivery: Option<crate::SalesDelivery>,
    #[serde(default)]
    pub sales_return: Option<crate::SalesReturn>,
    pub opening: bool,
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub customer_id: i64,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub exchange_rate: Option<Decimal>,
    pub issue_date: Option<String>,
    pub due_date: Option<String>,
    pub description: Option<String>,
    #[serde(deserialize_with = "money")]
    pub total: Money,
    #[serde(deserialize_with = "money")]
    pub functional_total: Money,
    #[serde(deserialize_with = "optional_money")]
    pub outstanding: Option<Money>,
    #[serde(deserialize_with = "optional_money")]
    pub functional_outstanding: Option<Money>,
    pub document_reference: Option<String>,
    /// Frozen party code captured at issue; `None` on drafts and discarded
    /// drafts (resolve live customer facts via `customer_id`).
    pub party_code: Option<String>,
    /// Frozen party name captured at issue; `None` on drafts and discarded
    /// drafts (resolve live customer facts via `customer_id`).
    pub party_name: Option<String>,
    /// Its fiscal document (e-invoice) and how to start one.
    #[serde(default, skip_serializing_if = "crate::Fiscal::is_empty")]
    pub fiscal: crate::Fiscal,
    /// An opening invoice a later opening register replaced: kept as source
    /// evidence, it owes nothing and was never paid.
    #[serde(default)]
    pub replaced: bool,
    /// Where an issued invoice's money is; absent on anything else.
    #[serde(default)]
    pub payment_status: Option<bilibi_finance_ledger::PaymentStatus>,
    /// Days past the due date while money is still owed.
    #[serde(default)]
    pub days_overdue: Option<i64>,
}

impl DocumentPageRow {
    /// Says where the money is, read against `as_of`.
    pub(crate) fn settle(&mut self, as_of: jiff::civil::Date) {
        let owed = owed(
            &self.kind,
            &self.status,
            self.replaced,
            self.total,
            self.outstanding,
            self.due_date.as_deref(),
            as_of,
        );
        self.payment_status = owed.map(|o| o.payment_status);
        self.days_overdue = owed.and_then(|o| o.days_overdue);
    }
}

/// Where an invoice's money is on `as_of`: only an issued invoice that was
/// not replaced has an answer.
pub(crate) fn owed(
    kind: &str,
    status: &str,
    replaced: bool,
    total: Money,
    outstanding: Option<Money>,
    due_date: Option<&str>,
    as_of: jiff::civil::Date,
) -> Option<bilibi_finance_ledger::Owed> {
    if kind != "invoice" || status != "issued" || replaced {
        return None;
    }
    Some(bilibi_finance_ledger::Owed::of(
        total.amount(),
        outstanding?.amount(),
        due_date.and_then(|day| day.parse().ok()),
        as_of,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allocation {
    #[serde(default)]
    pub id: i64,
    pub document_id: i64,
    pub currency_code: String,
    pub invoice_exchange_rate: Decimal,
    pub exchange_rate: Decimal,
    #[serde(deserialize_with = "money")]
    pub amount: Money,
    #[serde(deserialize_with = "money")]
    pub settled_amount: Money,
    #[serde(deserialize_with = "money")]
    pub cash_received: Money,
    #[serde(deserialize_with = "money")]
    pub discount_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_settled_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_cash_received: Money,
    #[serde(deserialize_with = "money")]
    pub functional_discount_amount: Money,
    #[serde(deserialize_with = "money")]
    pub realized_fx_gain_loss: Money,
    #[serde(default)]
    pub cash_discount_term_id: Option<i64>,
    #[serde(default)]
    pub discount_account_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fiscal_credit_note: Option<bilibi_finance_ledger::FiscalStanding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fiscal_debit_note: Option<bilibi_finance_ledger::FiscalStanding>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentReversal {
    pub reversal_date: String,
    pub reason: String,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub reversed_by_user_id: i64,
    pub reversed_by_impersonator_id: Option<i64>,
    pub reversed_at: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payment {
    pub id: i64,
    pub series_id: i64,
    pub customer_id: i64,
    pub payment_number: i64,
    pub payment_reference: String,
    pub payment_date: String,
    #[serde(deserialize_with = "money")]
    pub amount: Money,
    #[serde(deserialize_with = "money")]
    pub discount_total: Money,
    #[serde(deserialize_with = "money")]
    pub functional_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_discount_total: Money,
    #[serde(deserialize_with = "money")]
    pub realized_fx_gain_loss: Money,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub exchange_rate: Decimal,
    pub rate_type: Option<String>,
    pub deposit_account_id: i64,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub allocations: Vec<Allocation>,
    pub reversal: Option<PaymentReversal>,
}

// Storage has already enforced numeric(20,4); arithmetic uses the actual
// book's minor units before persistence, not this storage-scale conversion.
pub(crate) fn money<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Money, D::Error> {
    let amount = <Decimal as Deserialize>::deserialize(deserializer)?;
    Money::new(amount, MinorUnits::new(4).expect("storage scale")).map_err(serde::de::Error::custom)
}

pub(crate) fn optional_money<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Money>, D::Error> {
    let amount = <Option<Decimal> as Deserialize>::deserialize(deserializer)?;
    amount
        .map(|a| {
            Money::new(a, MinorUnits::new(4).expect("storage scale"))
                .map_err(serde::de::Error::custom)
        })
        .transpose()
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    /// 1–500; absent means 100.
    pub limit: Option<i64>,
    /// Exclusive positive record ID.
    pub after: Option<i64>,
}
impl Page {
    pub(crate) fn bounds(&self) -> Result<(i64, i64)> {
        let limit = self.limit.unwrap_or(100);
        if !(1..=500).contains(&limit) || self.after.is_some_and(|id| id <= 0) {
            return Err(ReceivableError::InvalidOption);
        }
        Ok((limit, self.after.unwrap_or(0)))
    }
}
#[derive(Clone, Debug, Default)]
pub struct DocumentQuery {
    pub source: Option<String>,
    pub page: Page,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub customer_id: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct PaymentQuery {
    pub list: ListRequest,
    pub customer_id: Option<i64>,
    /// `posted` or `reversed`.
    pub status: Option<String>,
    /// Only receipts applied to this invoice.
    pub document_id: Option<i64>,
}

/// Company letterhead and footer used when regenerating issued documents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InvoiceLayout {
    pub company_name: String,
    pub registration_number: String,
    pub tax_number: String,
    pub payment_terms: String,
    pub bank_details: String,
    pub address: String,
    pub contact: String,
    pub footer: String,
}
