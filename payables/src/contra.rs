//! Payables' side of contra settlements (`bilibi_finance_ledger::CONTRA_PAYABLES`).
use crate::{
    balances, invalid,
    store::{self, Table},
    Payables, PayablesError, MODULE, POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_ledger::{
    ContraFuture, ContraOpenItem, ContraPayablesDefinition, ContraPayablesSide, ContraSideDocument,
    ContraSideParty, FieldError, LedgerError, MinorUnits, Money, PartyLinks, RecordContraReversal,
    RecordContraSide, CONTRA_PAYABLES,
};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Payables>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Payables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate payables contra binding".into()))
}

fn owner() -> Result<&'static Payables, LedgerError> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or(LedgerError::Failed(Error::Internal))
}

async fn auth(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    cap: &str,
) -> Result<(), LedgerError> {
    bilibi_company::authorize_work_target(client, scope, company_id, cap)
        .await
        .map(|_| ())
        .map_err(|e| match e {
            Error::Forbidden | Error::Unauthorized => LedgerError::Unauthorized,
            Error::NotFound => LedgerError::CompanyNotFound,
            other => LedgerError::Failed(other),
        })
}

fn to_ledger(err: PayablesError) -> LedgerError {
    match err {
        PayablesError::Unauthorized => LedgerError::Unauthorized,
        PayablesError::CompanyNotFound => LedgerError::CompanyNotFound,
        PayablesError::CompanyArchived => LedgerError::CompanyArchived,
        PayablesError::Invalid(fields) => LedgerError::Invalid(fields),
        PayablesError::Ledger(e) => e,
        PayablesError::Failed(e) => LedgerError::Failed(e),
        other => LedgerError::Invalid(vec![FieldError::new(
            "payable_document_id",
            other.to_string(),
        )]),
    }
}

fn money_from_dec(dec: Decimal, units: i16) -> Result<Money, LedgerError> {
    let minor = MinorUnits::new(i64::from(units)).ok_or(Error::Internal)?;
    Money::new(dec, minor).map_err(|_| LedgerError::Failed(Error::Internal))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContraSettlement {
    pub id: i64,
    pub contra_id: i64,
    pub contra_number: i64,
    pub contra_reference: String,
    pub contra_date: String,
    pub document_id: i64,
    pub vendor_id: i64,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub book_currency_code: String,
    #[serde(deserialize_with = "read_money")]
    pub amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_settled_amount: Money,
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(default)]
    pub reversed: bool,
    #[serde(default)]
    pub reversal_date: Option<String>,
    #[serde(default)]
    pub reversal_reason: Option<String>,
    #[serde(default)]
    pub reversal_entry_id: Option<i64>,
    #[serde(default)]
    pub reversal_entry_number: Option<i64>,
}

fn read_money<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Money, D::Error> {
    let amount =
        Decimal::from_str_exact(&String::deserialize(d)?).map_err(serde::de::Error::custom)?;
    Money::new(amount.normalize(), MinorUnits::new(4).unwrap()).map_err(serde::de::Error::custom)
}

struct Side;

impl ContraPayablesSide for Side {
    fn authorize_post<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, ()> {
        Box::pin(async move { auth(client, scope, company_id, POST_PAYMENTS).await })
    }

    fn list_open_parties<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, Vec<ContraSideParty>> {
        Box::pin(async move {
            let ap = owner()?;
            auth(client, scope, company_id, VIEW).await?;
            let rows = client
                .query(
                    "SELECT DISTINCT v.id, v.record_kind, v.record_id \
                     FROM finance_payables_documents d \
                     JOIN finance_payables_vendors v \
                       ON d.party_key = ('vendor:' || v.id::text) \
                       AND v.tenant_id = d.tenant_id AND v.company_id = d.company_id \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 \
                       AND d.document_type = 'bill' AND d.status = 'posted' \
                       AND NOT EXISTS ( \
                         SELECT 1 FROM finance_payables_bill_supplier_issues x \
                         WHERE x.tenant_id=d.tenant_id AND x.company_id=d.company_id AND x.document_id=d.id \
                       ) \
                       AND NOT EXISTS ( \
                         SELECT 1 FROM finance_payables_opening_items i \
                         JOIN finance_payables_opening_decisions x \
                           ON x.replaces_batch_id = i.batch_id AND x.tenant_id = $1 AND x.company_id = $2 \
                         WHERE i.tenant_id = $1 AND i.company_id = $2 AND i.document_id = d.id \
                       ) \
                       AND finance_payables_residual($1, $2, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) > 0",
                    &[&scope.tenant(), &company_id],
                )
                .await?;
            let parties = rows
                .iter()
                .map(|row| {
                    let id: String = row.get(2);
                    Ok((row.get(1), id.parse().map_err(|_| Error::Internal)?))
                })
                .collect::<bilibi_database::Result<Vec<(String, i64)>>>()?;
            let mut names = PartyLinks::new(&ap.parties)
                .identities(client, scope, &parties)
                .await?;
            Ok(rows
                .iter()
                .zip(parties)
                .map(|(row, party)| {
                    let (party_code, party_name) = names.remove(&party).map_or_else(
                        || (String::new(), format!("{} #{}", party.0, party.1)),
                        |named| (named.code, named.name),
                    );
                    ContraSideParty {
                        party_kind: party.0,
                        party_id: party.1,
                        party_code,
                        party_name,
                        subledger_party_id: row.get(0),
                    }
                })
                .collect())
        })
    }

    fn list_open_bills<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        party_kind: &'a str,
        party_id: i64,
    ) -> ContraFuture<'a, Vec<ContraOpenItem>> {
        Box::pin(async move {
            let ap = owner()?;
            auth(client, scope, company_id, VIEW).await?;
            let book = ap.ledger.get_book_on(client, scope, company_id).await?;
            let rows = client
                .query(
                    "SELECT d.id, COALESCE(NULLIF(btrim(d.party_document_number), ''), 'BILL #' || COALESCE(d.document_number, d.id)::text), \
                            d.document_number, d.document_date::text, d.due_date::text, \
                            d.currency_code, d.exchange_rate, d.payable_account_id, d.total, \
                            finance_payables_residual($1, $2, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) AS open_balance, \
                            finance_payables_functional_residual($1, $2, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) AS functional_open_balance \
                     FROM finance_payables_documents d \
                     JOIN finance_payables_vendors v \
                       ON d.party_key = ('vendor:' || v.id::text) \
                       AND v.tenant_id = d.tenant_id AND v.company_id = d.company_id \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 \
                       AND v.record_kind = $3 AND v.record_id = $4 \
                       AND d.document_type = 'bill' AND d.status = 'posted' \
                       AND d.payable_account_id IS NOT NULL \
                       AND NOT EXISTS ( \
                         SELECT 1 FROM finance_payables_bill_supplier_issues x \
                         WHERE x.tenant_id=d.tenant_id AND x.company_id=d.company_id AND x.document_id=d.id \
                       ) \
                       AND NOT EXISTS ( \
                         SELECT 1 FROM finance_payables_opening_items i \
                         JOIN finance_payables_opening_decisions x \
                           ON x.replaces_batch_id = i.batch_id AND x.tenant_id = $1 AND x.company_id = $2 \
                         WHERE i.tenant_id = $1 AND i.company_id = $2 AND i.document_id = d.id \
                       ) \
                       AND finance_payables_residual($1, $2, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) > 0 \
                     ORDER BY d.document_date, d.id",
                    &[&scope.tenant(), &company_id, &party_kind, &party_id.to_string()],
                )
                .await?;
            let mut items = Vec::with_capacity(rows.len());
            for row in rows {
                let currency_code: String = row.get(5);
                let units = crate::currency::minor_units_for(client, &book, &currency_code).await?;
                let units_i16 = i16::from(units.get());
                items.push(ContraOpenItem {
                    id: row.get(0),
                    reference: row.get(1),
                    document_number: row.get(2),
                    document_date: row.get(3),
                    due_date: row.get(4),
                    currency_code,
                    currency_minor_units: units_i16,
                    exchange_rate: row.get(6),
                    account_id: row.get(7),
                    total: money_from_dec(row.get(8), units_i16)?,
                    open_balance: money_from_dec(row.get(9), units_i16)?,
                    functional_open_balance: money_from_dec(row.get(10), 4)?,
                });
            }
            Ok(items)
        })
    }

    fn inspect_bill<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        document_id: i64,
        contra_date: Date,
    ) -> ContraFuture<'a, ContraSideDocument> {
        Box::pin(async move {
            let ap = owner()?;
            auth(client, scope, company_id, VIEW).await?;
            auth(client, scope, company_id, POST_PAYMENTS).await?;
            let tenant = scope.tenant();
            let book = ap.ledger.get_book_on(client, scope, company_id).await?;
            let row = client
                .query_opt(
                    "SELECT d.id, COALESCE(NULLIF(btrim(d.party_document_number), ''), 'BILL #' || COALESCE(d.document_number, d.id)::text), \
                            v.id, v.record_kind, v.record_id, d.document_date::text, \
                            d.currency_code, d.exchange_rate, d.payable_account_id, \
                            finance_payables_residual($1, $2, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807), \
                            finance_payables_functional_residual($1, $2, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) \
                     FROM finance_payables_documents d \
                     JOIN finance_payables_vendors v \
                       ON d.party_key = ('vendor:' || v.id::text) \
                       AND v.tenant_id = d.tenant_id AND v.company_id = d.company_id \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 AND d.id = $3 \
                       AND d.document_type = 'bill' AND d.status = 'posted'",
                    &[&tenant, &company_id, &document_id],
                )
                .await?
                .ok_or_else(|| {
                    LedgerError::Invalid(vec![FieldError::new(
                        "payable_document_id",
                        "must identify a posted bill of a linked supplier in the current company",
                    )])
                })?;

            crate::orders::check_settlement_supplier(
                client,
                tenant,
                company_id,
                document_id,
                "payable_document_id",
            )
            .await
            .map_err(to_ledger)?;
            crate::opening::settlement_date(
                client,
                tenant,
                company_id,
                document_id,
                contra_date,
                "contra_date",
            )
            .await
            .map_err(to_ledger)?;

            let doc_date_str: String = row.get(5);
            let doc_date: Date = doc_date_str.parse().map_err(|_| Error::Internal)?;
            if contra_date < doc_date {
                return Err(LedgerError::Invalid(vec![FieldError::new(
                    "contra_date",
                    "cannot precede the bill's date",
                )]));
            }

            let currency_code: String = row.get(6);
            let txn_units = crate::currency::minor_units_for(client, &book, &currency_code).await?;
            let lowest =
                balances::lowest(client, tenant, company_id, document_id, contra_date).await?;
            let available = Money::new(lowest.amount(), txn_units).map_err(|_| {
                LedgerError::Invalid(vec![FieldError::new(
                    "payable_document_id",
                    "has no open balance at this date",
                )])
            })?;
            if !available.is_positive() {
                return Err(LedgerError::Invalid(vec![FieldError::new(
                    "payable_document_id",
                    "has no open balance at this date",
                )]));
            }

            let account_id: i64 = row.get::<_, Option<i64>>(8).ok_or_else(|| {
                to_ledger(invalid("payable_document_id", "has no payable account"))
            })?;
            let party_kind: String = row.get(3);
            let party_id: i64 = row
                .get::<_, String>(4)
                .parse()
                .map_err(|_| Error::Internal)?;
            let (party_code, party_name) = match PartyLinks::new(&ap.parties)
                .summary(client, scope, &party_kind, party_id)
                .await
            {
                Ok(facts) => (facts.code, facts.name),
                Err(LedgerError::Unauthorized) => (String::new(), String::new()),
                Err(e) => return Err(e),
            };
            let settings = store::settings(client, tenant, company_id)
                .await?
                .map(|(_, s)| s);
            let gain_acct = settings
                .as_ref()
                .and_then(|s| s.realized_fx_gain_account_id);
            let loss_acct = settings
                .as_ref()
                .and_then(|s| s.realized_fx_loss_account_id);

            Ok(ContraSideDocument {
                id: row.get(0),
                reference: row.get(1),
                party_kind,
                party_id,
                party_code,
                party_name,
                subledger_party_id: row.get(2),
                document_date: doc_date,
                currency_code,
                currency_minor_units: i16::from(txn_units.get()),
                exchange_rate: row.get(7),
                account_id,
                available_at_date: available,
                current_txn_outstanding: row.get(9),
                current_func_outstanding: row.get(10),
                realized_fx_gain_account_id: gain_acct,
                realized_fx_loss_account_id: loss_acct,
            })
        })
    }

    fn record_contra<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        record: RecordContraSide,
    ) -> ContraFuture<'a, ()> {
        Box::pin(async move {
            let tenant = scope.tenant();
            let user_id = scope.user();
            let imp_id = scope.impersonator().map(|i| i.user());
            let data = json!({
                "contra_id": record.contra_id,
                "contra_number": record.contra_number,
                "contra_reference": record.contra_reference,
                "contra_date": record.contra_date.to_string(),
                "document_id": record.document_id,
                "vendor_id": record.subledger_party_id,
                "currency_code": record.currency_code,
                "currency_minor_units": record.currency_minor_units,
                "book_currency_code": record.functional_currency_code,
                "bill_exchange_rate": record.exchange_rate,
                "amount": record.amount,
                "functional_settled_amount": record.functional_settled_amount,
                "entry_id": record.ledger_entry_id,
                "entry_number": record.ledger_entry_number,
                "recorded_by_user_id": user_id,
                "recorded_by_impersonator_id": imp_id,
            });
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_payables_contra_settlements(tenant_id,company_id,contra_id,contra_number,contra_reference,contra_date,document_id,vendor_id,currency_code,currency_minor_units,book_currency_code,bill_exchange_rate,amount,functional_settled_amount,entry_id,entry_number,recorded_by_user_id,recorded_by_impersonator_id) \
                             SELECT $1,$2,x.contra_id,x.contra_number,x.contra_reference,x.contra_date,x.document_id,x.vendor_id,x.currency_code,x.currency_minor_units,x.book_currency_code,x.bill_exchange_rate,x.amount,x.functional_settled_amount,x.entry_id,x.entry_number,x.recorded_by_user_id,x.recorded_by_impersonator_id \
                             FROM jsonb_populate_record(NULL::finance_payables_contra_settlements,$3) x \
                             RETURNING id, to_jsonb(finance_payables_contra_settlements)",
                            &[&tenant, &company_id, &data],
                        )
                        .await?;
                    let id: i64 = row.get(0);
                    let new: serde_json::Value = row.get(1);
                    Ok((
                        (),
                        vec![Change {
                            kind: Table::ContraSettlements.kind().into(),
                            id,
                            old: serde_json::Value::Null,
                            new,
                        }],
                    ))
                })
            })
            .await
            .map_err(LedgerError::Failed)
        })
    }

    fn record_reversal<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        reversal: RecordContraReversal,
    ) -> ContraFuture<'a, ()> {
        Box::pin(async move {
            let tenant = scope.tenant();
            let row = tx
                .sql()
                .query_opt(
                    "SELECT id FROM finance_payables_contra_settlements \
                     WHERE tenant_id=$1 AND company_id=$2 AND contra_id=$3",
                    &[&tenant, &company_id, &reversal.contra_id],
                )
                .await
                .map_err(Error::from)?
                .ok_or(Error::NotFound)?;
            let contra_settlement_id: i64 = row.get(0);
            let user_id = scope.user();
            let imp_id = scope.impersonator().map(|i| i.user());
            let data = json!({
                "contra_settlement_id": contra_settlement_id,
                "contra_id": reversal.contra_id,
                "reversal_date": reversal.reversal_date.to_string(),
                "reason": reversal.reason,
                "entry_id": reversal.ledger_entry_id,
                "entry_number": reversal.ledger_entry_number,
                "reversed_by_user_id": user_id,
                "reversed_by_impersonator_id": imp_id,
            });
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_payables_contra_reversals(tenant_id,company_id,contra_settlement_id,contra_id,reversal_date,reason,entry_id,entry_number,reversed_by_user_id,reversed_by_impersonator_id) \
                             SELECT $1,$2,x.contra_settlement_id,x.contra_id,x.reversal_date,x.reason,x.entry_id,x.entry_number,x.reversed_by_user_id,x.reversed_by_impersonator_id \
                             FROM jsonb_populate_record(NULL::finance_payables_contra_reversals,$3) x \
                             RETURNING id, to_jsonb(finance_payables_contra_reversals)",
                            &[&tenant, &company_id, &data],
                        )
                        .await?;
                    let id: i64 = row.get(0);
                    let new: serde_json::Value = row.get(1);
                    Ok((
                        (),
                        vec![Change {
                            kind: Table::ContraReversals.kind().into(),
                            id,
                            old: serde_json::Value::Null,
                            new,
                        }],
                    ))
                })
            })
            .await
            .map_err(LedgerError::Failed)
        })
    }
}

inventory::submit! {
    Contribution::new(
        CONTRA_PAYABLES,
        "finance/payables/contra",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &ContraPayablesDefinition { side: &Side }
    )
}
