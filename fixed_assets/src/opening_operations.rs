//! The opening operations. Titles, keys and capabilities are Fixed assets';
//! the review, the fence and what a commit does are the ledger's `subledger`.
use crate::*;
use bilibi_agent_api::{Channels, Definitions, Handler, Operation, OperationClient, DEFINITIONS};
use bilibi_finance_ledger::subledger::{
    self, Bound, Context, Desk, Import, Refusal, Stage, Subledger,
};
use bilibi_module_registry::{Contribution, Provenance};
use serde_json::{json, Value};
use std::marker::PhantomData;

static OWNER: Bound<FixedAssets> = Bound::new();
pub(super) fn bind(owner: Arc<FixedAssets>) -> bilibi_module_registry::Result<()> {
    OWNER.set(owner)
}

impl From<Refusal> for FixedAssetsError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Invalid(fields) => Self::Invalid(fields),
            Refusal::InvalidOption => Self::InvalidOption,
            Refusal::Ledger(e) => Self::Ledger(e),
            Refusal::Failed(e) => Self::Failed(e),
        }
    }
}

/// Fixed assets as the shared opening steps reach it. It stays private:
/// other modules keep to the facade.
#[derive(Clone, Copy)]
pub(super) struct Conversion<'a>(pub &'a FixedAssets);

impl std::ops::Deref for Conversion<'_> {
    type Target = FixedAssets;
    fn deref(&self) -> &FixedAssets {
        self.0
    }
}

impl Desk for Conversion<'_> {
    type Error = FixedAssetsError;
    const REGISTER: &'static Subledger = &crate::opening::REGISTER;

    fn desk() -> bilibi_agent_api::Result<Self> {
        OWNER.get().map(Conversion)
    }
    fn failure(error: FixedAssetsError) -> bilibi_agent_api::Error {
        failure(error)
    }
    fn ledger(&self) -> &Ledger {
        &self.ledger
    }
}

pub(super) fn failure(e: FixedAssetsError) -> bilibi_agent_api::Error {
    match e {
        FixedAssetsError::Unauthorized
        | FixedAssetsError::Ledger(LedgerError::Unauthorized)
        | FixedAssetsError::Payables(PayablesError::Unauthorized) => {
            bilibi_agent_api::Error::Forbidden
        }
        FixedAssetsError::Invalid(fields)
        | FixedAssetsError::Ledger(LedgerError::Invalid(fields)) => {
            bilibi_agent_api::Error::InvalidInput(
                fields
                    .into_iter()
                    .map(|e| (e.field.to_string(), vec![e.message]))
                    .collect(),
            )
        }
        FixedAssetsError::Failed(e) | FixedAssetsError::Ledger(LedgerError::Failed(e)) => e.into(),
        e => bilibi_agent_api::Error::InvalidInput(std::collections::BTreeMap::from([(
            "base".into(),
            vec![e.to_string()],
        )])),
    }
}
pub(super) fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| invalid("company_id", "must identify the current company"))
}
pub(super) async fn fence(
    c: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    subledger::fence(crate::opening::REGISTER.reviews, c, facts, consume).await
}
fn evidence_schema() -> Value {
    let history = json!({"type":"object","required":["kind","effective_date","reference","note"],"properties":{
        "kind":{"type":"string","enum":["impairment","impairment_reversal","disposal","residual_value_change","estimate_change"]},
        "effective_date":{"type":"string","format":"date"},
        "reference":{"type":"string","maxLength":500},
        "note":{"type":"string","maxLength":2000},
        "amount":{"type":"string","nullable":true},
        "residual_value":{"type":"string","nullable":true},
        "remaining_life_months":{"type":"integer","minimum":0,"maximum":1200,"nullable":true},
        "method":{"type":"string","maxLength":100,"nullable":true},
        "annual_rate":{"type":"string","nullable":true}
    }});
    let expense = json!({"type":"object","required":["from","through","amount","reference"],"properties":{
        "from":{"type":"string","format":"date"},"through":{"type":"string","format":"date"},
        "amount":{"type":"string"},"reference":{"type":"string","maxLength":500}
    }});
    let tax = json!({"type":"object","required":["from","through","qualifying_expenditure","allowances","reference"],"properties":{
        "from":{"type":"string","format":"date"},"through":{"type":"string","format":"date"},
        "qualifying_expenditure":{"type":"string"},"allowances":{"type":"string"},
        "reference":{"type":"string","maxLength":500}
    }});
    json!({"type":"array","description":"Optional source-only history and schedules, one record per source_id in this CSV batch. These facts never post or change prospective estimates.","items":{
        "type":"object","required":["source_id"],"properties":{
            "source_id":{"type":"string","maxLength":200},
            "history":{"type":"array","items":history},
            "source_period_expense":{"type":"array","items":expense},
            "tax_capital_allowances":{"type":"array","items":tax}
        }
    }})
}
fn schema() -> Value {
    subledger::opening_schema(
        "UTF-8 CSV; obtain the base 9-column header from opening.context, followed by optional dimension:<code> columns (a cell holds a value code, or is blank). Import the complete opening register, at most 500 rows.",
        &[],
        json!({"source_evidence":evidence_schema()}),
    )
}

inventory::submit! {Contribution::new(DEFINITIONS,"finance/fixed_assets.opening",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.fixed_assets.opening.context",title:"Read opening import context",summary:"Read the approved conversion entry, source balances, CSV header and retained import batch for the current company.",keywords:&["conversion"],capability:VIEW,input:subledger::opening_context_schema,output:subledger::output,handler:Handler::Read(&Context::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.fixed_assets.opening.stage",title:"Stage opening source batch",summary:"Retain one immutable source batch for a resumable register. Identical retries are safe. Reconcile only after all batches are committed, with approval independent of every staging preparer.",keywords:&["conversion"],capability:ACQUIRE,input:||subledger::stage_schema(schema()),output:subledger::output,handler:Handler::SafeWrite(&Stage::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.fixed_assets.opening.import",title:"Opening asset register",summary:"Preview a complete opening register and exact reconciliation, then approve once. Retain source evidence without a new acquisition, supply or tax posting. Identical retries return the retained batch. Requires approval independent of the opening source preparer.",keywords:&["conversion"],capability:ACQUIRE,input:schema,output:subledger::output,handler:Handler::SafeWrite(&Import::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[bilibi_agent_api::Guide {key:"finance.fixed_assets.opening",title:"Opening asset register",summary:"Convert source registers without duplicating opening postings.",keywords:&["conversion"],capability:VIEW,body:include_str!("../opening-guide.md")}]})}
