//! A supplier is the Core party plus the vendor relationship. Supply Chain
//! publishes `supply_chain/purchasing.supplier_registered`; this subscriber
//! keeps a payables row so a bill can name it, with the publisher's own
//! supplier ID so its orders are found (`order_lines`). The Suppliers page also
//! reads the relationship directly, so the row is visible before delivery.
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Error};
use bilibi_events::{
    Event, EventType, On, Subscribe, Subscriber, SubscriberFuture, EVENTS, SUBSCRIBERS,
};
use bilibi_module_registry::{Contribution, Provenance};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

use crate::MODULE;

pub(crate) const VENDOR_REGISTERED: &str = "finance/payables.vendor_registered";
const SUPPLIER_REGISTERED: &str = "supply_chain/purchasing.supplier_registered";

inventory::submit! {
    Contribution::new(EVENTS, VENDOR_REGISTERED, Provenance {
        module: MODULE,
        source: file!(),
        line: line!(),
    }, &EventType { version: 1 })
}

inventory::submit! {
    Contribution::new(SUBSCRIBERS, "finance/payables.supplier_registered", Provenance {
        module: MODULE,
        source: file!(),
        line: line!(),
    }, &Subscriber {
        events: &[On { event: SUPPLIER_REGISTERED, versions: &[1] }],
        handler: &SupplierRegistered,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LinkedParty {
    pub kind: String,
    pub id: i64,
    pub code: String,
    pub name: String,
}

/// The company's current suppliers in Companies that have no payables row.
pub(crate) async fn shared(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> bilibi_database::Result<Vec<LinkedParty>> {
    let rows = client
        .query(
            "SELECT 'company', c.id, COALESCE(c.code, ''), c.name \
             FROM company_relationships r \
             JOIN company_relationship_roles role \
               ON role.tenant_id = r.tenant_id AND role.id = r.role_id AND role.code = 'vendor' \
             JOIN companies c \
               ON c.tenant_id = r.tenant_id AND c.id = r.target_organisation_id AND c.deleted_at IS NULL \
             WHERE r.tenant_id = $1 AND r.source_organisation_id = $2 AND r.unlinked_at IS NULL \
               AND r.target_organisation_id IS NOT NULL \
               AND (r.effective_from IS NULL OR r.effective_from <= (SELECT base_company_today($1,$2))) \
               AND (r.effective_to IS NULL OR r.effective_to >= (SELECT base_company_today($1,$2))) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM finance_payables_vendors v \
                 WHERE v.tenant_id = r.tenant_id AND v.company_id = r.source_organisation_id \
                   AND v.record_kind = 'company' AND v.record_id = c.id::text) \
             UNION ALL \
             SELECT 'person', p.id, '', p.name \
             FROM company_relationships r \
             JOIN company_relationship_roles role \
               ON role.tenant_id = r.tenant_id AND role.id = r.role_id AND role.code = 'vendor' \
             JOIN persons p \
               ON p.tenant_id = r.tenant_id AND p.id = r.target_person_id AND p.retired_at IS NULL \
             WHERE r.tenant_id = $1 AND r.source_organisation_id = $2 AND r.unlinked_at IS NULL \
               AND r.target_person_id IS NOT NULL \
               AND (r.effective_from IS NULL OR r.effective_from <= (SELECT base_company_today($1,$2))) \
               AND (r.effective_to IS NULL OR r.effective_to >= (SELECT base_company_today($1,$2))) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM finance_payables_vendors v \
                 WHERE v.tenant_id = r.tenant_id AND v.company_id = r.source_organisation_id \
                   AND v.record_kind = 'person' AND v.record_id = p.id::text) \
             ORDER BY 3, 4",
            &[&tenant, &company],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(LinkedParty {
                kind: row.try_get(0)?,
                id: row.try_get(1)?,
                code: row.try_get(2)?,
                name: row.try_get(3)?,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct Registered {
    company_id: i64,
    party_kind: String,
    party_id: i64,
    #[serde(default)]
    supplier_id: Option<i64>,
    order_id: Option<i64>,
}

struct SupplierRegistered;
impl Subscribe for SupplierRegistered {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let registered: Registered =
                serde_json::from_value(event.payload.clone()).map_err(|_| Error::Invalid)?;
            if !matches!(registered.party_kind.as_str(), "company" | "person") {
                return Ok(Vec::new());
            }
            let tenant = scope.tenant();
            let company = registered.company_id;
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant, &company],
            )
            .await?;
            let mut changes = link(
                tx,
                tenant,
                company,
                &registered.party_kind,
                registered.party_id,
                registered.supplier_id,
                true,
            )
            .await?;
            // The upgrade refresh carries only identity. It must never rewind
            // newer order quantities or fill a different company's lines.
            if let (Some(order), Some(supplier)) = (registered.order_id, registered.supplier_id) {
                let rows = tx.query(
                    "WITH prior AS MATERIALIZED (
                       SELECT id,to_jsonb(l) AS before FROM finance_payables_order_lines l
                       WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 AND supplier_id IS NULL
                     )
                     UPDATE finance_payables_order_lines l SET supplier_id=$4,updated_at=timezone('UTC',clock_timestamp())
                     FROM prior WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.id=prior.id
                     RETURNING l.id,prior.before,to_jsonb(l)", &[&tenant,&company,&order,&supplier]).await?;
                changes.extend(rows.iter().map(|row| {
                    crate::store::update_change(
                        crate::store::Table::OrderLines,
                        row.get(0),
                        row.get(1),
                        row.get(2),
                    )
                }));
            }
            Ok(changes)
        })
    }
}

/// Called with the company lock by both registration and order snapshots.
pub(crate) async fn link(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    kind: &str,
    party: i64,
    supplier: Option<i64>,
    register: bool,
) -> bilibi_database::Result<Vec<Change>> {
    if !matches!(kind, "company" | "person") || party <= 0 {
        return Err(Error::Invalid);
    }
    let record_id = party.to_string();
    let existing = tx
        .query_opt(
            "SELECT id, order_supplier_id, to_jsonb(v) FROM finance_payables_vendors v \
             WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
            &[&tenant, &company, &kind, &record_id],
        )
        .await?;
    if let Some(existing) = existing {
        let (id, linked, old): (i64, Option<i64>, Value) =
            (existing.get(0), existing.get(1), existing.get(2));
        if supplier.is_none() || linked == supplier {
            return Ok(Vec::new());
        }
        let new: Value = tx
            .query_one(
                "UPDATE finance_payables_vendors SET order_supplier_id=$2,
                 updated_at=timezone('UTC',clock_timestamp())
                 WHERE id=$1 AND tenant_id=$3 AND company_id=$4
                 RETURNING to_jsonb(finance_payables_vendors)",
                &[&id, &supplier, &tenant, &company],
            )
            .await?
            .get(0);
        return Ok(vec![Change {
            kind: "finance.payables.vendor".into(),
            id,
            old,
            new,
        }]);
    }
    if !register {
        return Ok(Vec::new());
    }
    let row = tx
        .query_one(
            "INSERT INTO finance_payables_vendors(tenant_id,company_id,record_kind,record_id,
             order_supplier_id,payment_terms_days,active,inserted_at,updated_at)
             VALUES($1,$2,$3,$4,$5,0,true,timezone('UTC',clock_timestamp()),timezone('UTC',clock_timestamp()))
             RETURNING id, to_jsonb(finance_payables_vendors)",
            &[&tenant, &company, &kind, &record_id, &supplier],
        )
        .await?;
    Ok(vec![Change {
        kind: "finance.payables.vendor".into(),
        id: row.get(0),
        old: json!({}),
        new: row.get(1),
    }])
}
