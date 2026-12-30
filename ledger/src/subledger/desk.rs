//! What a module supplies to take over its open items and settle its credits,
//! and the one order those steps run in. A page and an agent both come through
//! the operations over these traits.
use super::{CreditSubledger, PreparedSettlement, Refusal, Subledger};
use crate::{Ledger, Money, OpeningContext};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::RegistryError;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, OnceLock};

/// A module's facade as its operations reach it: bound once at boot.
pub struct Bound<T>(OnceLock<Arc<T>>);

impl<T> Bound<T> {
    #[expect(
        clippy::new_without_default,
        reason = "a static needs the const constructor"
    )]
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub fn set(&self, owner: Arc<T>) -> bilibi_module_registry::Result<()> {
        self.0
            .set(owner)
            .map_err(|_| RegistryError::Service("duplicate opening import binding".into()))
    }

    pub fn get(&self) -> bilibi_agent_api::Result<&T> {
        Ok(self.0.get().map(Arc::as_ref).ok_or(Error::Internal)?)
    }
}

/// The module behind the shared operations. A module implements this and the
/// traits below on a private type that borrows its facade, never on the facade
/// itself, so a sibling module cannot reach these steps.
pub trait Desk: Sized + Send + Sync {
    type Error: From<Refusal> + From<crate::LedgerError> + From<Error> + Send;
    const REGISTER: &'static Subledger;

    fn desk() -> bilibi_agent_api::Result<Self>;
    fn failure(error: Self::Error) -> bilibi_agent_api::Error;
    fn ledger(&self) -> &Ledger;
}

/// A source checked for reconciling.
pub enum Prepared<Records> {
    /// An exact retry of this batch, which is already reconciled.
    Recorded(Value),
    New(Box<Reconciliation<Records>>),
}

/// A register that agrees with the opening entry, ready to approve.
pub struct Reconciliation<Records> {
    pub review: Value,
    pub opening: OpeningContext,
    pub records: Records,
    /// What the source explains of each opening account, signed as the ledger
    /// signs it.
    pub balances: BTreeMap<i64, Money>,
    /// The accounts taken over from the register it replaces.
    pub replaced: BTreeSet<i64>,
}

impl<Records> Prepared<Records> {
    pub fn review(&self) -> Value {
        match self {
            Self::Recorded(batch) => {
                serde_json::json!({"state":"reconciled","batch":batch,"already_imported":true,"rows":[],"posts":false})
            }
            Self::New(new) => new.review.clone(),
        }
    }
}

/// A module that takes over open items at conversion.
pub trait OpeningDesk: Desk {
    /// The list a person opens to see what was imported.
    const PAGE: &'static str;
    /// The checked rows, as the module keeps them until it records them.
    type Records: Send;

    /// Proves the import capability and holds the company against other
    /// writers, refusing an archived one.
    fn authorize_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// What a source file must match, for the company's readers.
    fn opening_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;

    /// Checks and reviews one batch of a staged source.
    fn prepare_opening_stage(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;

    /// Checks and reviews the whole source.
    fn prepare_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Prepared<Self::Records>, Self::Error>> + Send;

    /// Records the batch and its open items, and answers the batch.
    fn record_opening(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
        opening: &OpeningContext,
        records: Self::Records,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;

    /// The input to reconcile, with a staged source read back.
    fn resolve_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send {
        async move {
            self.authorize_opening(c, s, company).await?;
            Ok(Self::REGISTER.resolve(c, s, company, input).await?)
        }
    }

    /// Keeps one batch of a staged source.
    fn stage_opening_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send {
        async move {
            let review = self
                .prepare_opening_stage(tx.sql(), s, company, input)
                .await?;
            Ok(Self::REGISTER
                .keep_stage(tx, s, company, input, review)
                .await?)
        }
    }

    /// Reconciles the source: approves it, records its items, and recognizes
    /// the opening accounts they explain. An exact retry answers the batch.
    fn import_opening_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send {
        async move {
            let register = Self::REGISTER;
            let input = &self.resolve_opening(tx.sql(), s, company, input).await?;
            let new = match self.prepare_opening(tx.sql(), s, company, input).await? {
                Prepared::Recorded(batch) => return Ok(batch),
                Prepared::New(new) => *new,
            };
            let approval = register
                .approval(tx.sql(), s, company, &new.opening, input)
                .await?;
            self.ledger()
                .check_approval(tx, s, company, &approval)
                .await?;
            let batch = self
                .record_opening(tx, s, company, input, &new.opening, new.records)
                .await?;
            register
                .recognize(
                    self.ledger(),
                    tx,
                    s,
                    company,
                    &batch,
                    input,
                    new.balances,
                    &new.replaced,
                )
                .await?;
            Ok(register
                .record_decision(tx, s, company, batch, input, new.review)
                .await?)
        }
    }
}

/// A module whose register can hold credits, and settles them.
pub trait CreditDesk: Desk {
    const CREDITS: &'static CreditSubledger;

    /// The documents a credit can be applied to and the accounts a refund can
    /// move through.
    fn credit_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;

    /// Checks one settlement: `apply`, `refund` or `reverse`.
    fn prepare_credit(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        action: &str,
        input: &Value,
    ) -> impl Future<Output = Result<PreparedSettlement, Self::Error>> + Send;

    /// Each control's subledger balance beside the ledger's, at one `pins`
    /// tuple of entry, opening batch and settlement.
    fn tie_out_controls(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        as_of: Date,
        pins: (Option<i64>, Option<i64>, Option<i64>),
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;

    fn settle_credit_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        action: &str,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send {
        async move {
            let prepared = self
                .prepare_credit(tx.sql(), s, company, action, input)
                .await?;
            Ok(Self::CREDITS
                .record(self.ledger(), tx, s, company, prepared)
                .await?)
        }
    }
}
