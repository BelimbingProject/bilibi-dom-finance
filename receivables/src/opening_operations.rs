//! The opening and credit operations. Titles, keys and capabilities are
//! Receivables'; the review, the fence and what a commit does are the ledger's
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

static OWNER: Bound<Receivables> = Bound::new();
pub(super) fn bind(owner: Arc<Receivables>) -> bilibi_module_registry::Result<()> {
    OWNER.set(owner)
}

impl From<Refusal> for ReceivableError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Invalid(fields) => Self::Invalid(
                fields
                    .into_iter()
                    .map(|e| FieldError {
                        field: e.field.into(),
                        line: None,
                        message: e.message,
                    })
                    .collect(),
            ),
            Refusal::InvalidOption => Self::InvalidOption,
            Refusal::Ledger(e) => Self::Ledger(e),
            Refusal::Failed(e) => Self::Failed(e),
        }
    }
}

/// Receivables as the shared opening and credit steps reach it. It stays private:
/// other modules keep to the facade.
#[derive(Clone, Copy)]
pub(super) struct Conversion<'a>(pub &'a Receivables);

impl std::ops::Deref for Conversion<'_> {
    type Target = Receivables;
    fn deref(&self) -> &Receivables {
        self.0
    }
}

impl Desk for Conversion<'_> {
    type Error = ReceivableError;
    const REGISTER: &'static Subledger = &crate::opening::REGISTER;

    fn desk() -> bilibi_agent_api::Result<Self> {
        OWNER.get().map(Conversion)
    }
    fn failure(error: ReceivableError) -> bilibi_agent_api::Error {
        crate::agent_operations::failure(error, "csv")
    }
    fn ledger(&self) -> &Ledger {
        &self.ledger
    }
}

fn schema() -> Value {
    subledger::classified_schema(
        &["series_id"],
        json!({"series_id":{"type":"integer","minimum":1,"description":"Dedicated active invoice numbering series for imported opening items."}}),
    )
}
/// How a foreign refund names its exchange rate.
fn rate() -> Value {
    json!({"exchange_rate":{"type":"string","maxLength":40},"rate_type":{"type":"string","maxLength":32}})
}

inventory::submit! {Contribution::new(DEFINITIONS,"finance/receivables.opening",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.receivables.opening.context",title:"Read opening import context",summary:"Read the approved conversion entry, source balances, CSV header and retained import batch for the current company.",keywords:&["conversion"],capability:VIEW,input:subledger::opening_context_schema,output:subledger::output,handler:Handler::Read(&Context::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.receivables.opening.stage",title:"Stage opening source batch",summary:"Retain one immutable source batch for a resumable register. Identical retries are safe. Reconcile only after all batches are committed, with approval independent of every staging preparer.",keywords:&["conversion"],capability:ISSUE,input:||subledger::stage_schema(schema()),output:subledger::output,handler:Handler::SafeWrite(&Stage::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.receivables.opening.import",title:"Opening invoices",summary:"Preview a complete opening register and exact reconciliation, then approve once. Retain source evidence without a new acquisition, supply or tax posting. Identical retries return the retained batch. Requires approval independent of the opening source preparer.",keywords:&["conversion"],capability:ISSUE,input:schema,output:subledger::output,handler:Handler::SafeWrite(&Import::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[bilibi_agent_api::Guide {key:"finance.receivables.opening",title:"Opening invoices",summary:"Convert source registers without duplicating opening postings.",keywords:&["conversion"],capability:VIEW,body:include_str!("../opening-guide.md")}]})}
inventory::submit! {Contribution::new(DEFINITIONS,"finance/receivables.credit",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.receivables.credit.apply",title:"Apply customer credit",summary:"Apply a retained customer credit to the same party's invoice or bill. Same-control application posts no entry; different controls transfer the amount between saved controls. Rechecks every dated residual.",keywords:&["credit","conversion"],capability:POST_PAYMENTS,input:||subledger::credit_schema("apply", rate()),output:subledger::output,handler:Handler::SafeWrite(&Credit::<Conversion>("apply", PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.receivables.credit.refund",title:"Refund customer credit",summary:"Record the refund of a retained customer credit with its owned cash and control entry, approval and source evidence in one transaction.",keywords:&["credit","refund"],capability:POST_PAYMENTS,input:||subledger::credit_schema("refund", rate()),output:subledger::output,handler:Handler::SafeWrite(&Credit::<Conversion>("refund", PhantomData)),channels:Channels::Every,step_up:&[]},
 Operation{key:"finance.receivables.settlement.reverse",title:"Reverse credit settlement",summary:"Append a dated reversal of an application or refund and reverse its owned entry when present. Keep the original event and restore its item balances.",keywords:&["credit","reversal"],capability:POST_PAYMENTS,input:||subledger::credit_schema("reverse", rate()),output:subledger::output,handler:Handler::SafeWrite(&Credit::<Conversion>("reverse", PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[]})}
inventory::submit! {Contribution::new(DEFINITIONS,"finance/receivables.credit-context",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.receivables.credit.context",title:"Read credit settlement choices",summary:"Read eligible same-party targets and cash accounts. Search document references and page with next_after_id.",keywords:&["credit"],capability:VIEW,input:||subledger::credit_context_schema(rate()),output:subledger::output,handler:Handler::Read(&CreditContext::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[]})}
inventory::submit! {Contribution::new(DEFINITIONS,"finance/receivables.control-tie-out",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{operations:&[
 Operation{key:"finance.receivables.control.tie_out",title:"Read control account tie-out",summary:"Read each saved control's signed subledger balance, actual ledger balance and other owners' differences at one complete accounting tuple.",keywords:&["credit","conversion","tie-out"],capability:VIEW,input:subledger::tie_out_schema,output:subledger::output,handler:Handler::Read(&ControlTieOut::<Conversion>(PhantomData)),channels:Channels::Every,step_up:&[]}
],guides:&[]})}
