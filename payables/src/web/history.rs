//! Which changes the History of each Payables page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{
    APPROVE_DOCUMENTS, APPROVE_MATCH, CREATE_DOCUMENTS, MANAGE_SETTINGS, POST_DOCUMENTS,
    POST_PAYMENTS, SUBMIT_PAYMENTS, VIEW,
};
use bilibi_authz::history::{HistoryOwner, HistorySet, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::history::{
    may_edit, rows, At, Changes, CompanyRecord, CompanySets, Part, LATEST,
};
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::{OrganisationDirectory, ProofFuture, Scope};
use std::collections::BTreeMap;

bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["bills", "payments"],
    Shows::None("Each row opens a page that has a History.")
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["payment_new"],
    Shows::None("The payment does not exist until the form is saved.")
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["aged"],
    Shows::None("A report: nothing is edited on this page.")
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["vendors"],
    Shows::Owner {
        owner: &Suppliers,
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["bill"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_payables_documents",
            at: At::Current,
            view: VIEW,
            editors: &[
                CREATE_DOCUMENTS,
                APPROVE_DOCUMENTS,
                POST_DOCUMENTS,
                APPROVE_MATCH
            ],
            changes: Changes::Own(&["finance.payables.document"])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["payment"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_payables_payment_requests",
            at: At::Current,
            view: VIEW,
            editors: &[SUBMIT_PAYMENTS, POST_PAYMENTS],
            changes: Changes::Parts(&[
                Part {
                    kind: "finance.payables.payment_request",
                    title: "Payment",
                    name: &[],
                    under: None,
                    appended: false
                },
                // Approved or rejected, once for each payment.
                Part {
                    kind: "finance.payables.payment_request_event",
                    title: "Payment",
                    name: &["event"],
                    under: Some("request_id"),
                    appended: true
                }
            ])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["payment_batch"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_payables_payment_batches",
            at: At::Current,
            view: VIEW,
            editors: &[POST_PAYMENTS],
            changes: Changes::Own(&["finance.payables.payment_batch"])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["advance"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_payables_prepayments",
            at: At::Current,
            view: VIEW,
            editors: &[POST_PAYMENTS],
            changes: Changes::Parts(&[
                Part {
                    kind: "finance.payables.prepayment_allocation",
                    title: "Applied to bills",
                    name: &[],
                    under: Some("prepayment_id"),
                    appended: true
                },
                Part {
                    kind: "finance.payables.prepayment_reversal",
                    title: "Reversal",
                    name: &[],
                    under: Some("prepayment_id"),
                    appended: true
                }
            ])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/payables",
    PAGES,
    ["setup"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[
                HistorySet::new(
                    "finance.payables.settings",
                    "Payables settings",
                    &[],
                    &[MANAGE_SETTINGS]
                ),
                HistorySet::new(
                    "finance.payables.tax_code",
                    "Tax code",
                    &["name"],
                    &[MANAGE_SETTINGS]
                ),
                HistorySet::new(
                    "finance.payables.bank_account",
                    "Bank account",
                    &["bank_account_number"],
                    &[MANAGE_SETTINGS]
                )
            ]
        },
        query: &[],
    }
);

/// The suppliers edited in the list, each headed by the company's name. A
/// supplier's audited values hold only the company's record number.
struct Suppliers;
impl HistoryOwner for Suppliers {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(company) = scope.current_company().map(|company| company.get()) else {
                return Ok(None);
            };
            let client = db.get().await?;
            if reader == Reader::Editor
                && !may_edit(&**client, scope, company, VIEW, &[MANAGE_SETTINGS]).await?
            {
                return Ok(None);
            }
            // The panel lists the latest changes, and each change moves its
            // supplier's `updated_at`, so the suppliers changed last hold
            // every change it can list.
            let changed: Vec<(i64, OrganisationId)> = client
                .query(
                    "SELECT id,record_id::bigint FROM finance_payables_vendors \
                     WHERE tenant_id=$1 AND company_id=$2 ORDER BY updated_at DESC,id DESC LIMIT $3",
                    &[&scope.tenant(), &company, &LATEST],
                )
                .await?
                .iter()
                .map(|row| {
                    let party = OrganisationId::new(row.get(1)).map_err(|_| Error::Internal)?;
                    Ok((row.get(0), party))
                })
                .collect::<Result<_, Error>>()?;
            let parties: Vec<OrganisationId> = changed.iter().map(|(_, party)| *party).collect();
            let names: BTreeMap<i64, String> = bilibi_company::Directory
                .named(&**client, scope, &parties)
                .await?
                .into_iter()
                .map(|company| (company.id.get(), company.name))
                .collect();
            Ok(rows(
                "finance.payables.vendor",
                changed
                    .iter()
                    .map(|(id, party)| {
                        let title = names.get(&party.get()).map_or("Supplier", String::as_str);
                        TrailSet::new("finance.payables.vendor", title, &[]).of(id)
                    })
                    .collect(),
            ))
        })
    }
}
