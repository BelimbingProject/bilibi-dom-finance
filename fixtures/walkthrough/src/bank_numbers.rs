//! Bank account numbers: a person reads them in full in the browser; an AI
//! agent, a queued job and every saved write answer show the last four only,
//! and a payment file's lines are left out of an export review for them.
use bilibi_agent_api::page::{PageContracts, SERVICE as PAGE_CONTRACTS};
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_database::Db;
use bilibi_module_registry::Services;
use bilibi_tenancy::{ProofFuture, Scope};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const SUPPLIER: &str = "8001234567";
const PAYING: &str = "9900112233";
const INVOICE: [&str; 4] = [
    "5566-7788 9900",
    "5566/7788/9900",
    "5566\u{2013}7788\u{2011}9900",
    "5566\t7788_9900",
];
pub const INVOICE_TEXT: &str = "Example Bank, branch 12\nAccount 5566-7788 9900\n\
     Second 5566/7788/9900\nThird 5566\u{2013}7788\u{2011}9900\nFourth 5566\t7788_9900";
pub const INVOICE_MASKED: &str = "Example Bank, branch 12\nAccount •••• 9900\n\
     Second •••• 9900\nThird •••• 9900\nFourth •••• 9900";

struct Held<'a>(&'a Scope);
impl PlanAuthority for Held<'_> {
    fn verify<'a>(&'a self, _tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.0.clone(),
                credential_binding: "walkthrough:bank-numbers".into(),
            })
        })
    }
}

/// Whether any of the numbers appears in full anywhere in `value`.
fn full(value: &Value) -> bool {
    let text = value.to_string();
    [SUPPLIER, PAYING]
        .iter()
        .chain(&INVOICE)
        .any(|number| text.contains(json!(number).to_string().trim_matches('"')))
}

/// The first field called `name` anywhere in `value`.
pub fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    match value {
        Value::Object(fields) => fields
            .get(name)
            .or_else(|| fields.values().find_map(|v| field(v, name))),
        Value::Array(items) => items.iter().find_map(|v| field(v, name)),
        _ => None,
    }
}

/// `person`'s readers who are not a person in the browser: an AI agent over the
/// API and over MCP, and a queued job.
pub async fn readers(db: &Db, person: &Scope) -> Outcome<[Scope; 3]> {
    let connection: i64 = db
        .get()
        .await?
        .query_one(
            "INSERT INTO core_agent_connections(tenant_id,user_id,person_id,agent_id,expires_at) \
             SELECT tenant_id,id,person_id,'bank-numbers-walkthrough',now()+interval '1 hour' \
             FROM users WHERE tenant_id=$1 AND id=$2 RETURNING id",
            &[&person.tenant(), &person.user()],
        )
        .await?
        .get(0);
    let api = person
        .clone()
        .for_agent(connection, None, "bank-numbers".into(), None);
    let mcp = api.clone().over_mcp();
    Ok([api, mcp, person.clone().in_job()])
}

/// What one operation's review answers `scope`.
pub async fn review(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    key: &str,
    input: &Value,
) -> Outcome<Value> {
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let shown = plans
        .preview(db, &Held(scope), &step(key, input.clone()))
        .await?;
    assert_eq!(shown["valid"], true, "{key}: {shown}");
    Ok(shown["results"].clone())
}

fn step(key: &str, input: Value) -> [PlannedOperation; 1] {
    [PlannedOperation {
        key: key.into(),
        input,
    }]
}

/// Proves a review that carries the receivables setup: the bank details in full
/// for a person in the browser, masked for agents and jobs.
pub async fn setup_review(
    db: &mut Db,
    services: &Services,
    person: &Scope,
    key: &str,
    input: &Value,
    readers: &[Scope],
) -> Outcome<()> {
    let shown = review(db, services, person, key, input).await?;
    assert_eq!(field(&shown, "bank_details"), Some(&json!(INVOICE_TEXT)));
    for reader in readers {
        let hidden = review(db, services, reader, key, input).await?;
        assert_eq!(field(&hidden, "bank_details"), Some(&json!(INVOICE_MASKED)));
    }
    Ok(())
}

/// Proves the masking on Company 001 for `vendor`, the paying account `cash`
/// and the invoice layout. `person` is a manager's own browser session.
pub async fn verify(
    db: &mut Db,
    services: &Services,
    person: &Scope,
    vendor: i64,
    cash: i64,
    (receivable, income): (i64, i64),
) -> Outcome<()> {
    let contracts = services.get::<PageContracts>(PAGE_CONTRACTS)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let [api, mcp, job] = readers(db, person).await?;

    // Each write is reviewed twice, by the person and by the agent, then saved
    // by the person: the saved answer is what a review keeps for its agent.
    let writes = [
        step(
            "finance.payables.vendor.update",
            json!({"company_id":1,"vendor_id":vendor,"bank_account_number":SUPPLIER}),
        ),
        step(
            "finance.payables.bank_account.put",
            json!({"company_id":1,"ledger_account_id":cash,"bank_account_number":PAYING}),
        ),
        step(
            "finance.receivables.setup.configure",
            json!({"company_id":1,"receivable_account_id":receivable,"income_account_id":income,"invoice_layout":{"bank_details":INVOICE_TEXT}}),
        ),
    ];
    for write in &writes {
        let shown = plans.preview(db, &Held(person), write).await?;
        assert_eq!(shown["valid"], true, "{shown}");
        assert!(full(&shown["results"]), "a person reviews the full number");
        let hidden = plans.preview(db, &Held(&mcp), write).await?;
        assert_eq!(hidden["valid"], true, "{hidden}");
        assert!(!full(&hidden["results"]), "{}", hidden["results"]);
        let saved = plans.commit(db, person, &Held(person), write).await?;
        assert!(!full(&saved["results"]), "{}", saved["results"]);
        // Saving the same values again through the agent door also answers masked.
        let saved = plans.commit(db, &mcp, &Held(&mcp), write).await?;
        assert!(!full(&saved["results"]), "{}", saved["results"]);
    }

    for (key, input, pointer, number, masked) in [
        (
            "finance.payables.vendor.get",
            json!({"company_id":1,"vendor_id":vendor}),
            "/bank_account_number",
            SUPPLIER,
            "•••• 4567",
        ),
        (
            "finance.payables.vendor.list",
            json!({"company_id":1,"after_id":vendor-1,"page_size":1}),
            "/records/0/bank_account_number",
            SUPPLIER,
            "•••• 4567",
        ),
        (
            "finance.payables.bank_account.list",
            json!({"company_id":1}),
            "/records/0/bank_account_number",
            PAYING,
            "•••• 2233",
        ),
        (
            "finance.receivables.setup.get",
            json!({"company_id":1}),
            "/setup/invoice_layout/bank_details",
            INVOICE_TEXT,
            INVOICE_MASKED,
        ),
    ] {
        let answer = contracts.read(db, person, key, &input).await?;
        assert_eq!(answer["result"].pointer(pointer), Some(&json!(number)));
        for reader in [&api, &mcp, &job] {
            let answer = contracts.read(db, reader, key, &input).await?;
            assert_eq!(answer["result"].pointer(pointer), Some(&json!(masked)));
            assert!(!full(&answer), "{key}: {answer}");
        }
    }

    // A masked value sent back never replaces the real number.
    for write in [
        step(
            "finance.payables.vendor.update",
            json!({"company_id":1,"vendor_id":vendor,"bank_account_number":"•••• 4567"}),
        ),
        step(
            "finance.payables.bank_account.put",
            json!({"company_id":1,"ledger_account_id":cash,"bank_account_number":"•••• 2233"}),
        ),
        step(
            "finance.receivables.setup.configure",
            json!({"company_id":1,"invoice_layout":{"bank_details":INVOICE_MASKED}}),
        ),
    ] {
        let refused = plans.preview(db, &Held(&mcp), &write).await?;
        assert_eq!(refused["valid"], false, "{refused}");
        assert!(refused.to_string().contains("masked number"), "{refused}");
    }
    // Leaving the number out keeps it.
    let terms = step(
        "finance.payables.vendor.update",
        json!({"company_id":1,"vendor_id":vendor,"payment_terms_days":45}),
    );
    assert_eq!(plans.preview(db, &Held(&mcp), &terms).await?["valid"], true);
    plans.commit(db, &mcp, &Held(&mcp), &terms).await?;
    let answer = contracts
        .read(
            db,
            person,
            "finance.payables.vendor.get",
            &json!({"company_id":1,"vendor_id":vendor}),
        )
        .await?;
    assert_eq!(answer["result"]["bank_account_number"], SUPPLIER);
    println!("bank numbers: full for a person in the browser; last four for agents, jobs and saved answers; a masked value sent back is refused");
    Ok(())
}
