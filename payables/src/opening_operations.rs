//! The opening and credit operations. Titles, keys and capabilities are
//! Payables'; the review, the fence and what a commit does are the ledger's
//! `subledger`.
use crate::*;
use bilibi_agent_api::{Channels, Definitions, Handler, Operation, DEFINITIONS};
use bilibi_finance_ledger::subledger::{
    self, Bound, Context, ControlTieOut, Credit, CreditContext, Desk, Import, Refusal, Stage,
    Subledger,
};
use bilibi_module_registry::{Contribution, Provenance};
use serde_json::{json, Value};
use std::marker::PhantomData;

static OWNER: Bound<Payables> = Bound::new();
pub(super) fn bind(owner: Arc<Payables>) -> bilibi_module_registry::Result<()> {
    OWNER.set(owner)
}

impl From<Refusal> for PayablesError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Invalid(fields) => Self::Invalid(fields),
            Refusal::InvalidOption => Self::InvalidOption,
            Refusal::Ledger(e) => Self::Ledger(e),
            Refusal::Failed(e) => Self::Failed(e),
        }
    }
}

/// Payables as the shared opening and credit steps reach it. It stays private:
/// other modules keep to the facade.
#[derive(Clone, Copy)]
pub(super) struct Conversion<'a>(pub &'a Payables);

impl std::ops::Deref for Conversion<'_> {
    type Target = Payables;
    fn deref(&self) -> &Payables {
        self.0
    }
}

impl Desk for Conversion<'_> {
    type Error = PayablesError;
    const REGISTER: &'static Subledger = &crate::opening::REGISTER;

    fn desk() -> bilibi_agent_api::Result<Self> {
        OWNER.get().map(Conversion)
    }
    fn failure(error: PayablesError) -> bilibi_agent_api::Error {
        crate::agent_operations::error(error, "csv")
    }
    fn ledger(&self) -> &Ledger {
        &self.ledger
    }
}

fn schema() -> Value {
    subledger::classified_schema(&[], json!({}))
}
/// How a foreign refund names its exchange rate.
fn rate() -> Value {
    json!({"exchange_rate":{"type":"string","maxLength":32,"description":"Optional explicit exchange rate for foreign-currency refunds."}})
}

inventory::submit! {Contribution::new(DEFINITIONS,"finance/payables.opening",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.payables.opening.context",title:"Read opening import context",summary:"Read the approved conversion entry, source balances, CSV header and retained import batch for the current company.",keywords:&["conversion"],capability:VIEW,input:subledger::opening_context_schema,output:subledger::output,handler:Handler::Read(&Context::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.payables.opening.stage",title:"Stage opening source batch",summary:"Retain one immutable source batch for a resumable register. Identical retries are safe. Reconcile only after all batches are committed, with approval independent of every staging preparer.",keywords:&["conversion"],capability:POST_DOCUMENTS,input:||subledger::stage_schema(schema()),output:subledger::output,handler:Handler::SafeWrite(&Stage::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.payables.opening.import",title:"Opening bills",summary:"Preview a complete opening register and exact reconciliation, then approve once. Retain source evidence without a new acquisition, supply or tax posting. Identical retries return the retained batch. Requires approval independent of the opening source preparer.",keywords:&["conversion"],capability:POST_DOCUMENTS,input:schema,output:subledger::output,handler:Handler::SafeWrite(&Import::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[bilibi_agent_api::Guide {key:"finance.payables.opening",title:"Opening bills",summary:"Convert source registers without duplicating opening postings.",keywords:&["conversion"],capability:VIEW,body:include_str!("../opening-guide.md")}]})}
inventory::submit! {Contribution::new(DEFINITIONS,"finance/payables.credit",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.payables.credit.apply",title:"Apply supplier credit",summary:"Apply a retained supplier credit to the same party's invoice or bill. Same-control application posts no entry; different controls transfer the amount between saved controls. Rechecks every dated residual.",keywords:&["credit","conversion"],capability:POST_PAYMENTS,input:||subledger::credit_schema("apply", rate()),output:subledger::output,handler:Handler::SafeWrite(&Credit::<Conversion>("apply", PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.payables.credit.refund",title:"Receive supplier refund",summary:"Record the refund of a retained supplier credit with its owned cash and control entry, approval and source evidence in one transaction.",keywords:&["credit","refund"],capability:POST_PAYMENTS,input:||subledger::credit_schema("refund", rate()),output:subledger::output,handler:Handler::SafeWrite(&Credit::<Conversion>("refund", PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.payables.settlement.reverse",title:"Reverse credit settlement",summary:"Append a dated reversal of an application or refund and reverse its owned entry when present. Keep the original event and restore its item balances.",keywords:&["credit","reversal"],capability:POST_PAYMENTS,input:||subledger::credit_schema("reverse", rate()),output:subledger::output,handler:Handler::SafeWrite(&Credit::<Conversion>("reverse", PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[]})}
inventory::submit! {Contribution::new(DEFINITIONS,"finance/payables.credit-context",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.payables.credit.context",title:"Read credit settlement choices",summary:"Read eligible same-party targets and cash accounts. Search document references and page with next_after_id.",keywords:&["credit"],capability:VIEW,input:||subledger::credit_context_schema(rate()),output:subledger::output,handler:Handler::Read(&CreditContext::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[]})}
inventory::submit! {Contribution::new(DEFINITIONS,"finance/payables.control-tie-out",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.payables.control.tie_out",title:"Read control account tie-out",summary:"Read each saved control's signed subledger balance, actual ledger balance and other owners' differences at one complete accounting tuple.",keywords:&["credit","conversion","tie-out"],capability:VIEW,input:subledger::tie_out_schema,output:subledger::output,handler:Handler::Read(&ControlTieOut::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[]})}
