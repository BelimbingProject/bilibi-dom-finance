//! Contra settlements: offsetting an open receivable invoice against an open
//! payable bill for the same Core party in one audited ledger posting.
//!
//! `ledger` owns the contra coordinator, ledger posting and owned reversal;
//! `receivables` and `payables` each contribute their side through
//! [`CONTRA_RECEIVABLES`] and [`CONTRA_PAYABLES`] without depending on each other.
pub mod operations;
mod posting;

use crate::{
    agent_operations::authorize_on, invalid, EntryOwner, Ledger, LedgerError, ListPage,
    ListRequest, Money, MutationTransaction, Result, MODULE, POST_ENTRIES, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error};
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::OnceLock};

pub const CONTRA_RECEIVABLES: &str = "finance/ledger.contra_receivables";
pub const CONTRA_PAYABLES: &str = "finance/ledger.contra_payables";

pub type ContraFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContraParty {
    pub party_kind: String,
    pub party_id: i64,
    pub party_code: String,
    pub party_name: String,
    pub customer_id: i64,
    pub vendor_id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContraSideParty {
    pub party_kind: String,
    pub party_id: i64,
    pub party_code: String,
    pub party_name: String,
    pub subledger_party_id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContraOpenItem {
    pub id: i64,
    pub reference: String,
    pub document_number: Option<i64>,
    pub document_date: String,
    pub due_date: String,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub exchange_rate: Decimal,
    pub account_id: i64,
    pub total: Money,
    pub open_balance: Money,
    pub functional_open_balance: Money,
}

#[derive(Clone, Debug)]
pub struct ContraSideDocument {
    pub id: i64,
    pub reference: String,
    pub party_kind: String,
    pub party_id: i64,
    pub party_code: String,
    pub party_name: String,
    pub subledger_party_id: i64,
    pub document_date: Date,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub exchange_rate: Decimal,
    pub account_id: i64,
    pub available_at_date: Money,
    pub current_txn_outstanding: Decimal,
    pub current_func_outstanding: Decimal,
    pub realized_fx_gain_account_id: Option<i64>,
    pub realized_fx_loss_account_id: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct RecordContraSide {
    pub contra_id: i64,
    pub contra_number: i64,
    pub contra_reference: String,
    pub contra_date: Date,
    pub document_id: i64,
    pub subledger_party_id: i64,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub exchange_rate: Decimal,
    pub amount: Money,
    pub functional_settled_amount: Money,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
}

#[derive(Clone, Debug)]
pub struct RecordContraReversal {
    pub contra_id: i64,
    pub reversal_date: Date,
    pub reason: String,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
}

pub trait ContraReceivablesSide: Send + Sync {
    fn authorize_post<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, ()>;

    fn list_open_parties<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, Vec<ContraSideParty>>;

    fn list_open_invoices<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        party_kind: &'a str,
        party_id: i64,
    ) -> ContraFuture<'a, Vec<ContraOpenItem>>;

    fn inspect_invoice<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        document_id: i64,
        contra_date: Date,
    ) -> ContraFuture<'a, ContraSideDocument>;

    fn record_contra<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        record: RecordContraSide,
    ) -> ContraFuture<'a, ()>;

    fn record_reversal<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        reversal: RecordContraReversal,
    ) -> ContraFuture<'a, ()>;
}

pub trait ContraPayablesSide: Send + Sync {
    fn authorize_post<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, ()>;

    fn list_open_parties<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, Vec<ContraSideParty>>;

    fn list_open_bills<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        party_kind: &'a str,
        party_id: i64,
    ) -> ContraFuture<'a, Vec<ContraOpenItem>>;

    fn inspect_bill<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        document_id: i64,
        contra_date: Date,
    ) -> ContraFuture<'a, ContraSideDocument>;

    fn record_contra<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        record: RecordContraSide,
    ) -> ContraFuture<'a, ()>;

    fn record_reversal<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        reversal: RecordContraReversal,
    ) -> ContraFuture<'a, ()>;
}

pub struct ContraReceivablesDefinition {
    pub side: &'static dyn ContraReceivablesSide,
}

pub struct ContraPayablesDefinition {
    pub side: &'static dyn ContraPayablesSide,
}

fn owned(entry: &Entry, what: &str) -> bilibi_module_registry::Result<()> {
    if entry.id.starts_with(entry.provenance.module) {
        return Ok(());
    }
    Err(RegistryError::Contribution(format!(
        "invalid {what} contribution {} at {}:{}",
        entry.id, entry.provenance.source, entry.provenance.line
    )))
}

fn validate_receivables(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    if entries.len() > 1 {
        return Err(RegistryError::Contribution(
            "multiple contra receivables handlers".into(),
        ));
    }
    for entry in entries {
        entry.get::<ContraReceivablesDefinition>()?;
        owned(entry, "contra receivables")?;
    }
    Ok(())
}

fn validate_payables(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    if entries.len() > 1 {
        return Err(RegistryError::Contribution(
            "multiple contra payables handlers".into(),
        ));
    }
    for entry in entries {
        entry.get::<ContraPayablesDefinition>()?;
        owned(entry, "contra payables")?;
    }
    Ok(())
}

inventory::submit! { Consumer::new::<ContraReceivablesDefinition>(CONTRA_RECEIVABLES, MODULE, validate_receivables) }
inventory::submit! { Consumer::new::<ContraPayablesDefinition>(CONTRA_PAYABLES, MODULE, validate_payables) }

static RECEIVABLES_SIDE: OnceLock<Option<&'static dyn ContraReceivablesSide>> = OnceLock::new();
static PAYABLES_SIDE: OnceLock<Option<&'static dyn ContraPayablesSide>> = OnceLock::new();

pub(crate) fn bind() -> bilibi_module_registry::Result<()> {
    let catalog = Catalog::discover(&bilibi_module_registry::discover()?)?;
    let mut ar = None;
    for entry in catalog.entries::<ContraReceivablesDefinition>(CONTRA_RECEIVABLES)? {
        ar = Some(entry.get::<ContraReceivablesDefinition>()?.side);
    }
    let mut ap = None;
    for entry in catalog.entries::<ContraPayablesDefinition>(CONTRA_PAYABLES)? {
        ap = Some(entry.get::<ContraPayablesDefinition>()?.side);
    }
    let dup = || RegistryError::Service("duplicate ledger contra binding".into());
    RECEIVABLES_SIDE.set(ar).map_err(|_| dup())?;
    PAYABLES_SIDE.set(ap).map_err(|_| dup())
}

fn sides() -> Result<(
    &'static dyn ContraReceivablesSide,
    &'static dyn ContraPayablesSide,
)> {
    let ar = RECEIVABLES_SIDE
        .get()
        .copied()
        .flatten()
        .ok_or_else(|| invalid("base", "Receivables is not installed."))?;
    let ap = PAYABLES_SIDE
        .get()
        .copied()
        .flatten()
        .ok_or_else(|| invalid("base", "Payables is not installed."))?;
    Ok((ar, ap))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContraReversal {
    pub id: i64,
    pub contra_id: i64,
    pub reversal_date: String,
    pub reason: String,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub reversed_by_user_id: i64,
    pub reversed_by_impersonator_id: Option<i64>,
    pub reversed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contra {
    pub id: i64,
    pub company_id: i64,
    pub contra_number: i64,
    pub contra_reference: String,
    pub contra_date: String,
    pub party_kind: String,
    pub party_id: i64,
    pub party_code: String,
    pub party_name: String,
    pub customer_id: i64,
    pub vendor_id: i64,
    pub receivable_document_id: i64,
    pub receivable_document_reference: String,
    pub payable_document_id: i64,
    pub payable_document_reference: String,
    pub receivable_account_id: i64,
    pub payable_account_id: i64,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub amount: Money,
    pub functional_receivable_amount: Money,
    pub functional_payable_amount: Money,
    pub realized_fx_gain_loss: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    #[serde(default)]
    pub reversal: Option<ContraReversal>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContraContext {
    pub book_currency_code: String,
    pub book_minor_units: i16,
    pub parties: Vec<ContraParty>,
    pub selected_party: Option<ContraParty>,
    pub open_invoices: Vec<ContraOpenItem>,
    pub open_bills: Vec<ContraOpenItem>,
    pub can_post: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ContraQuery {
    pub list: ListRequest,
    pub party_kind: Option<String>,
    pub party_id: Option<i64>,
    pub status: Option<String>,
}

#[derive(Clone, Debug)]
pub struct NewContra {
    pub party_kind: Option<String>,
    pub party_id: Option<i64>,
    pub receivable_document_id: i64,
    pub payable_document_id: i64,
    pub contra_date: Date,
    pub amount: String,
    pub reference: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ReverseContra {
    pub contra_id: i64,
    pub reversal_date: Date,
    pub reason: String,
}

pub(crate) fn contra_owner(contra_id: i64) -> EntryOwner {
    EntryOwner {
        module: MODULE.into(),
        record: format!("contra:{contra_id}"),
    }
}

pub(crate) fn format_contra_reference(number: i64) -> String {
    format!("CTR-{number:05}")
}

const CONTRA_SELECT: &str = "SELECT c.id, c.company_id, c.contra_number, c.contra_reference, \
 c.contra_date::text, c.party_kind, c.party_id, c.party_code, c.party_name, \
 c.customer_id, c.vendor_id, c.receivable_document_id, c.receivable_document_reference, \
 c.payable_document_id, c.payable_document_reference, c.receivable_account_id, c.payable_account_id, \
 c.currency_code, c.currency_minor_units, c.functional_currency_code, \
 c.amount, c.functional_receivable_amount, c.functional_payable_amount, \
 c.realized_fx_gain_loss, c.reference, c.description, \
 c.ledger_entry_id, c.ledger_entry_number, c.recorded_by_user_id, c.recorded_by_impersonator_id, \
 to_char(c.recorded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
 (SELECT jsonb_build_object( \
   'id', r.id, 'contra_id', r.contra_id, 'reversal_date', r.reversal_date::text, \
   'reason', r.reason, 'ledger_entry_id', r.ledger_entry_id, \
   'ledger_entry_number', r.ledger_entry_number, \
   'reversed_by_user_id', r.reversed_by_user_id, \
   'reversed_by_impersonator_id', r.reversed_by_impersonator_id, \
   'reversed_at', to_char(r.reversed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
 ) FROM finance_ledger_contra_reversals r \
  WHERE r.tenant_id = c.tenant_id AND r.company_id = c.company_id AND r.contra_id = c.id) \
 FROM finance_ledger_contras c";

fn row_money(dec: Decimal, units: i16) -> Result<Money> {
    let minor = crate::MinorUnits::new(i64::from(units)).ok_or(Error::Internal)?;
    Money::new(dec.normalize(), minor).map_err(|_| LedgerError::Failed(Error::Internal))
}

fn decode_contra(row: &tokio_postgres::Row) -> Result<Contra> {
    let units: i16 = row.get(18);
    let rev_val: Option<Value> = row.get(31);
    let reversal = rev_val
        .map(serde_json::from_value::<ContraReversal>)
        .transpose()
        .map_err(|_| Error::Internal)?;
    // Functional amounts use up to 4 decimal places matching numeric(20,4).
    let func_units: i16 = 4;
    Ok(Contra {
        id: row.get(0),
        company_id: row.get(1),
        contra_number: row.get(2),
        contra_reference: row.get(3),
        contra_date: row.get(4),
        party_kind: row.get(5),
        party_id: row.get(6),
        party_code: row.get(7),
        party_name: row.get(8),
        customer_id: row.get(9),
        vendor_id: row.get(10),
        receivable_document_id: row.get(11),
        receivable_document_reference: row.get(12),
        payable_document_id: row.get(13),
        payable_document_reference: row.get(14),
        receivable_account_id: row.get(15),
        payable_account_id: row.get(16),
        currency_code: row.get(17),
        currency_minor_units: units,
        functional_currency_code: row.get(19),
        amount: row_money(row.get(20), units)?,
        functional_receivable_amount: row_money(row.get(21), func_units)?,
        functional_payable_amount: row_money(row.get(22), func_units)?,
        realized_fx_gain_loss: row_money(row.get(23), func_units)?,
        reference: row.get(24),
        description: row.get(25),
        ledger_entry_id: row.get(26),
        ledger_entry_number: row.get(27),
        recorded_by_user_id: row.get(28),
        recorded_by_impersonator_id: row.get(29),
        recorded_at: row.get(30),
        reversal,
    })
}

impl Ledger {
    pub async fn contra_context(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        party: Option<(&str, i64)>,
    ) -> Result<ContraContext> {
        let client = db.get().await.map_err(Error::from)?;
        self.contra_context_on(&**client, scope, company_id, party)
            .await
    }

    pub async fn contra_context_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        party: Option<(&str, i64)>,
    ) -> Result<ContraContext> {
        authorize_on(client, scope, company_id, VIEW).await?;
        let book = self.get_book_on(client, scope, company_id).await?;
        let (ar, ap) = sides()?;
        let ar_parties = ar.list_open_parties(client, scope, company_id).await?;
        let ap_parties = ap.list_open_parties(client, scope, company_id).await?;
        let mut ap_map: BTreeMap<(String, i64), ContraSideParty> = ap_parties
            .into_iter()
            .map(|p| ((p.party_kind.clone(), p.party_id), p))
            .collect();
        let mut parties = Vec::new();
        for ar_party in ar_parties {
            let key = (ar_party.party_kind.clone(), ar_party.party_id);
            if let Some(ap_party) = ap_map.remove(&key) {
                parties.push(ContraParty {
                    party_kind: ar_party.party_kind,
                    party_id: ar_party.party_id,
                    party_code: if ar_party.party_code.is_empty() {
                        ap_party.party_code
                    } else {
                        ar_party.party_code
                    },
                    party_name: if ar_party.party_name.is_empty() {
                        ap_party.party_name
                    } else {
                        ar_party.party_name
                    },
                    customer_id: ar_party.subledger_party_id,
                    vendor_id: ap_party.subledger_party_id,
                });
            }
        }
        parties.sort_by(|a, b| {
            a.party_name
                .to_lowercase()
                .cmp(&b.party_name.to_lowercase())
                .then_with(|| a.party_code.cmp(&b.party_code))
                .then_with(|| a.party_id.cmp(&b.party_id))
        });

        let selected_party = party.and_then(|(kind, id)| {
            parties
                .iter()
                .find(|p| p.party_kind == kind && p.party_id == id)
                .cloned()
        });
        let (open_invoices, open_bills) = if let Some((kind, id)) = party {
            let inv = ar
                .list_open_invoices(client, scope, company_id, kind, id)
                .await?;
            let bills = ap
                .list_open_bills(client, scope, company_id, kind, id)
                .await?;
            (inv, bills)
        } else {
            (Vec::new(), Vec::new())
        };
        let can_post = authorize_on(client, scope, company_id, POST_ENTRIES)
            .await
            .is_ok()
            && ar.authorize_post(client, scope, company_id).await.is_ok()
            && ap.authorize_post(client, scope, company_id).await.is_ok();
        Ok(ContraContext {
            book_currency_code: book.currency_code,
            book_minor_units: book.minor_units.get() as i16,
            parties,
            selected_party,
            open_invoices,
            open_bills,
            can_post,
        })
    }

    pub async fn get_contra(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        contra_id: i64,
    ) -> Result<Contra> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_contra_on(&**client, scope, company_id, contra_id)
            .await
    }

    pub async fn get_contra_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        contra_id: i64,
    ) -> Result<Contra> {
        authorize_on(client, scope, company_id, VIEW).await?;
        let row = client
            .query_opt(
                &format!("{CONTRA_SELECT} WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.id=$3"),
                &[&scope.tenant(), &company_id, &contra_id],
            )
            .await?
            .ok_or_else(|| invalid("contra_id", "was not found in this company"))?;
        decode_contra(&row)
    }

    /// One page of the company's contra settlements, searched by reference,
    /// party, invoice or bill, newest first unless asked otherwise.
    pub async fn page_contras(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &ContraQuery,
    ) -> Result<ListPage<Contra>> {
        let client = db.get().await.map_err(Error::from)?;
        self.page_contras_on(&**client, scope, company_id, query)
            .await
    }

    pub async fn page_contras_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &ContraQuery,
    ) -> Result<ListPage<Contra>> {
        authorize_on(client, scope, company_id, VIEW).await?;
        let order = query.list.order_by(
            &[
                ("number", "c.id"),
                ("contra_date", "c.contra_date"),
                ("amount", "c.amount"),
            ],
            "c.id",
        );
        let (true, Some(order)) = (query.list.valid(), order) else {
            return Err(LedgerError::InvalidOption);
        };
        let status = match query.status.as_deref() {
            None | Some("all") => None,
            Some("posted") => Some("posted"),
            Some("reversed") => Some("reversed"),
            Some(_) => return Err(LedgerError::InvalidOption),
        };
        let tenant = scope.tenant();
        const FILTER: &str = " WHERE c.tenant_id=$1 AND c.company_id=$2 \
             AND ($3::text IS NULL OR c.party_kind=$3) \
             AND ($4::bigint IS NULL OR c.party_id=$4) \
             AND ($5::text IS NULL \
                  OR ($5='reversed')=EXISTS(SELECT 1 FROM finance_ledger_contra_reversals r WHERE r.tenant_id=c.tenant_id AND r.company_id=c.company_id AND r.contra_id=c.id)) \
             AND ($6='' \
                  OR strpos(lower(c.contra_reference),lower($6))>0 \
                  OR strpos(lower(c.party_name),lower($6))>0 \
                  OR strpos(lower(c.party_code),lower($6))>0 \
                  OR strpos(lower(c.receivable_document_reference),lower($6))>0 \
                  OR strpos(lower(c.payable_document_reference),lower($6))>0 \
                  OR strpos(lower(COALESCE(c.reference,'')),lower($6))>0)";
        let total: i64 = client
            .query_opt(
                &format!("SELECT count(*) FROM finance_ledger_contras c{FILTER}"),
                &[
                    &tenant,
                    &company_id,
                    &query.party_kind,
                    &query.party_id,
                    &status,
                    &query.list.search,
                ],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let (page, offset) = query.list.window(total);
        let rows = client
            .query(
                &format!("{CONTRA_SELECT}{FILTER} ORDER BY {order} LIMIT $7 OFFSET $8"),
                &[
                    &tenant,
                    &company_id,
                    &query.party_kind,
                    &query.party_id,
                    &status,
                    &query.list.search,
                    &query.list.page_size,
                    &offset,
                ],
            )
            .await?;
        Ok(ListPage {
            records: rows.iter().map(decode_contra).collect::<Result<_>>()?,
            total,
            page,
            page_size: query.list.page_size,
        })
    }

    pub async fn post_contra(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewContra,
    ) -> Result<Contra> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[VIEW, POST_ENTRIES],
                "finance.ledger.contra.post",
            )
            .await?;
        let result = self
            .post_contra_on(&mut tx, scope, company_id, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub async fn reverse_contra(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &ReverseContra,
    ) -> Result<Contra> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[POST_ENTRIES],
                "finance.ledger.contra.reverse",
            )
            .await?;
        let result = self
            .reverse_contra_on(&mut tx, scope, company_id, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
}
