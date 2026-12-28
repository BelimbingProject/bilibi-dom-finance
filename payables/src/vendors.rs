//! Vendor master. Core owns identity; a vendor's bills, payments and aged
//! balances are grouped under its one settlement key, `vendor:{id}`.
use crate::*;
use crate::{settings::account, store::Table};
use bilibi_database::Db;
use bilibi_finance_ledger::{AccountType, PartyFacts, PartyLinks, PartyRef};
use serde_json::{json, Value};
use std::collections::HashMap;

mod page;
pub(crate) use page::Supplier;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Vendor {
    pub id: i64,
    pub code: String,
    pub record_kind: String,
    pub record_id: String,
    pub payment_terms_days: i32,
    pub payable_account_id: Option<i64>,
    pub expense_account_id: Option<i64>,
    pub tax_code_id: Option<i64>,
    pub active: bool,
    #[serde(default)]
    pub bank_account_number: Option<String>,
    #[serde(default)]
    pub bank_code: Option<String>,
    #[serde(default)]
    pub payee_id: Option<String>,
    #[serde(default)]
    pub national_id: Option<String>,
    pub party: PartyFacts,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VendorInput {
    #[serde(default)]
    pub record_kind: Option<String>,
    #[serde(default)]
    pub record_id: Option<i64>,
    #[serde(default)]
    pub new_company: Option<Value>,
    #[serde(default)]
    pub new_person: Option<Value>,
    #[serde(default)]
    pub payment_terms_days: i32,
    #[serde(default)]
    pub payable_account_id: Option<i64>,
    #[serde(default)]
    pub expense_account_id: Option<i64>,
    #[serde(default)]
    pub tax_code_id: Option<i64>,
    pub active: bool,
    #[serde(default)]
    pub bank_account_number: Option<String>,
    #[serde(default)]
    pub bank_code: Option<String>,
    #[serde(default)]
    pub payee_id: Option<String>,
    #[serde(default)]
    pub national_id: Option<String>,
}
/// The bank details an extension sets on a vendor inside its own transaction.
/// A `None` field clears it; there is no "keep" form, so pass the current
/// value to keep it. Bank numbers never travel back to the caller.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VendorBankDetails {
    #[serde(default)]
    pub bank_account_number: Option<String>,
    #[serde(default)]
    pub bank_code: Option<String>,
}
/// The vendor a settlement key belongs to, when it is the key of a vendor of
/// this company.
pub(crate) async fn of_key(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    key: &str,
) -> bilibi_database::Result<Option<i64>> {
    let Some(id) = key
        .strip_prefix("vendor:")
        .and_then(|id| id.parse::<i64>().ok())
    else {
        return Ok(None);
    };
    if self::key(id) != key {
        return Ok(None);
    }
    Ok(c.query_opt(
        "SELECT id FROM finance_payables_vendors WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
        &[&tenant, &company, &id],
    )
    .await?
    .map(|r| r.get(0)))
}
/// Which of these settlement keys are of a vendor of this company, by key.
pub(crate) async fn of_keys(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    keys: &[&str],
) -> bilibi_database::Result<HashMap<String, i64>> {
    Ok(c.query(
        "SELECT 'vendor:' || id, id FROM finance_payables_vendors WHERE tenant_id=$1 AND company_id=$2 AND 'vendor:' || id = ANY($3)",
        &[&tenant, &company, &keys],
    )
    .await?
    .iter()
    .map(|row| (row.get(0), row.get(1)))
    .collect())
}
pub(crate) fn party(kind: Option<&str>, id: Option<&str>) -> Result<PartyRef> {
    match (kind, id.and_then(|id| id.parse().ok())) {
        (Some(kind), Some(id)) => Ok((kind.to_owned(), id)),
        _ => Err(Error::Invalid.into()),
    }
}
pub(crate) fn key(id: i64) -> String {
    format!("vendor:{id}")
}
impl Payables {
    pub(crate) async fn vendor_read_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Vendor> {
        self.vendors_by_id(c, s, company, &[id])
            .await?
            .pop()
            .ok_or_else(|| invalid("vendor_id", "is not a vendor of this company"))
    }
    /// These vendors of the company, in no particular order.
    pub(crate) async fn vendors_by_id(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        ids: &[i64],
    ) -> Result<Vec<Vendor>> {
        let rows = c.query("SELECT to_jsonb(v) FROM finance_payables_vendors v WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3)", &[&s.tenant(), &company, &ids]).await?;
        let rows = rows.iter().map(|row| row.get(0)).collect();
        self.with_parties(c, s, rows, true).await
    }
    /// Vendor rows with their Core parties, in a fixed number of reads. Without
    /// `contacts` a party has its code, name and status only.
    async fn with_parties(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        rows: Vec<Value>,
        contacts: bool,
    ) -> Result<Vec<Vendor>> {
        let parties = rows
            .iter()
            .map(|row| party(row["record_kind"].as_str(), row["record_id"].as_str()))
            .collect::<Result<Vec<_>>>()?;
        let facts = PartyLinks::new(&self.parties)
            .summaries(c, s, &parties, contacts)
            .await?;
        rows.into_iter()
            .zip(&parties)
            .map(|(mut row, party)| {
                let facts = facts.get(party).ok_or_else(|| {
                    invalid("record_id", "the linked Core party is not available")
                })?;
                row["code"] = json!(facts.code);
                row["party"] = json!(facts);
                serde_json::from_value(row).map_err(|_| Error::Invalid.into())
            })
            .collect()
    }
    pub async fn get_vendor(&self, db: &Db, s: &Scope, company: i64, id: i64) -> Result<Vendor> {
        let c = db.get().await.map_err(Error::from)?;
        self.vendor_on(&**c, s, company, id).await
    }
    /// Read on the caller's database unit, including the reader's party masking.
    pub async fn vendor_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Vendor> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        self.vendor_read_on(c, s, company, id).await
    }
    pub async fn list_vendors(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<Vendor>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        self.vendors_on(&**c, s, company, after, limit, true).await
    }
    pub(crate) async fn vendors_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        after: i64,
        limit: i64,
        contacts: bool,
    ) -> Result<Vec<Vendor>> {
        if after < 0 || !(1..=500).contains(&limit) {
            return Err(PayablesError::InvalidOption);
        }
        let rows = c.query("SELECT to_jsonb(v) FROM finance_payables_vendors v WHERE tenant_id=$1 AND company_id=$2 AND id>$3 ORDER BY id LIMIT $4", &[&s.tenant(), &company, &after, &limit]).await?;
        let rows = rows.iter().map(|row| row.get(0)).collect();
        self.with_parties(c, s, rows, contacts).await
    }
    pub(crate) async fn prepare_vendor(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        id: Option<i64>,
        input: &VendorInput,
    ) -> Result<Value> {
        if !(0..=3650).contains(&input.payment_terms_days) {
            return Err(invalid("payment_terms_days", "must be between 0 and 3650"));
        }
        let attrs = serde_json::to_value(input).map_err(|_| Error::Internal)?;
        let (kind, party_id, target, stored_expense) = if let Some(id) = id {
            let old = self.vendor_read_on(c, s, company, id).await?;
            if input.new_company.is_some()
                || input.new_person.is_some()
                || input
                    .record_kind
                    .as_ref()
                    .is_some_and(|k| k != &old.record_kind)
                || input.record_id.is_some_and(|id| id != old.party.id)
            {
                return Err(invalid("record_id", "the linked Core party cannot change"));
            }
            (
                old.record_kind,
                Some(old.party.id),
                Value::Null,
                old.expense_account_id,
            )
        } else {
            // A new company or person has no relationship yet, so name the role
            // to ask for before Core reviews the creation.
            if input.new_company.is_some() || input.new_person.is_some() {
                PartyLinks::new(&self.parties)
                    .authorize_new_relationship(c, s, company, "vendor")
                    .await?;
            }
            let target = PartyLinks::new(&self.parties)
                .prepare_target(&self.records, c, s, company, &attrs)
                .await?;
            if let Some(id) = target.id {
                if c.query_opt("SELECT id FROM finance_payables_vendors WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",&[&s.tenant(),&company,&target.kind,&id.to_string()]).await?.is_some(){return Err(invalid("record_id","is already a supplier of the current company"));}
            }
            let relationship = PartyLinks::new(&self.parties)
                .relationship(c, s, company, &target.kind, target.id, "vendor")
                .await?;
            let mut review = json!(target);
            review["relationship"] = relationship;
            (target.kind, target.id, review, None)
        };
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        if let Some(id) = input.payable_account_id {
            account(
                &accounts,
                id,
                "payable_account_id",
                &[AccountType::Liability],
            )?;
        }
        if let Some(id) = input.expense_account_id {
            let mut received = self
                .ledger
                .goods_received_accounts_on(c, s, company)
                .await?;
            received.extend(stored_expense);
            crate::settings::line_account(&accounts, id, "expense_account_id", &received)?;
        }
        if let Some(id) = input.tax_code_id {
            if !store::taxes(c, s.tenant(), company)
                .await?
                .iter()
                .any(|t| t.id == id && t.active)
            {
                return Err(invalid(
                    "tax_code_id",
                    "is not an active tax code of this company",
                ));
            }
        }
        let bank_account_number =
            crate::settings::optional(&input.bank_account_number, "bank_account_number", 64)?;
        let bank_code = crate::settings::optional(&input.bank_code, "bank_code", 32)?;
        let payee_id = crate::settings::optional(&input.payee_id, "payee_id", 64)?;
        let national_id = crate::settings::optional(&input.national_id, "national_id", 64)?;
        Ok(
            json!({"tenant_id":s.tenant(),"company_id":company,"record_kind":kind,"record_id":party_id.map(|id|id.to_string()),"_target":target,"payment_terms_days":input.payment_terms_days,"payable_account_id":input.payable_account_id,"expense_account_id":input.expense_account_id,"tax_code_id":input.tax_code_id,"active":input.active,"bank_account_number":bank_account_number,"bank_code":bank_code,"payee_id":payee_id,"national_id":national_id}),
        )
    }
    pub async fn create_vendor(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        company: i64,
        input: &VendorInput,
    ) -> Result<Vendor> {
        self.save_vendor(db, s, company, None, input).await
    }
    pub async fn update_vendor(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        company: i64,
        id: i64,
        input: &VendorInput,
    ) -> Result<Vendor> {
        self.save_vendor(db, s, company, Some(id), input).await
    }
    /// Set a vendor's bank details inside the caller's own audited
    /// transaction. An extension uses it from the `MutationTransaction` its
    /// operation already owns; this never opens or commits a transaction.
    /// `vendor.update` writes through the same function, so the permission,
    /// validation and audit row cannot drift. `None` clears a field.
    pub async fn update_vendor_bank_details(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        vendor_id: i64,
        details: &VendorBankDetails,
    ) -> Result<()> {
        join(tx, s, company, MANAGE_SETTINGS).await?;
        let bank_account_number =
            crate::settings::optional(&details.bank_account_number, "bank_account_number", 64)?;
        let bank_code = crate::settings::optional(&details.bank_code, "bank_code", 32)?;
        let tenant = s.tenant();
        let before = tx
            .sql()
            .query_opt(
                "SELECT to_jsonb(v) FROM finance_payables_vendors v WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &vendor_id],
            )
            .await?
            .map(|row| row.get::<_, Value>(0))
            .ok_or_else(|| invalid("vendor_id", "is not a vendor of this company"))?;
        if before["bank_account_number"].as_str() == bank_account_number.as_deref()
            && before["bank_code"].as_str() == bank_code.as_deref()
        {
            return Ok(());
        }
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "UPDATE finance_payables_vendors SET bank_account_number=$4, bank_code=$5, updated_at=timezone('UTC',clock_timestamp()) WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company, &vendor_id, &bank_account_number, &bank_code],
                )
                .await?;
                let after = store::raw(sql, Table::Vendors, tenant, company, vendor_id).await?;
                Ok((
                    (),
                    vec![store::update_change(Table::Vendors, vendor_id, before, after)],
                ))
            })
        })
        .await?;
        Ok(())
    }
    async fn save_vendor(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: Option<i64>,
        input: &VendorInput,
    ) -> Result<Vendor> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                MANAGE_SETTINGS,
                "finance.payables.vendor.save",
            )
            .await?;
        let v = self.save_vendor_on(&mut tx, s, company, id, input).await?;
        tx.commit().await?;
        Ok(v)
    }
    pub(crate) async fn save_vendor_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: Option<i64>,
        input: &VendorInput,
    ) -> Result<Vendor> {
        join(tx, s, company, MANAGE_SETTINGS).await?;
        let mut value = self.prepare_vendor(tx.sql(), s, company, id, input).await?;
        if id.is_none() {
            let attrs = serde_json::to_value(input).map_err(|_| Error::Internal)?;
            let party = PartyLinks::new(&self.parties)
                .compose_target(&self.records, tx, s, company, &attrs)
                .await?;
            PartyLinks::new(&self.parties)
                .assign_relationship(tx, s, company, &party, "vendor")
                .await?;
            value["record_kind"] = json!(party.kind);
            value["record_id"] = json!(party.id.to_string());
        }
        value
            .as_object_mut()
            .ok_or(Error::Internal)?
            .remove("_target");
        let reserved = if id.is_none() {
            let reserved: i64 = tx
                .sql()
                .query_one(
                    "SELECT nextval(pg_get_serial_sequence('finance_payables_vendors','id'))",
                    &[],
                )
                .await?
                .get(0);
            let key = key(reserved);
            if tx.sql().query_opt("SELECT id FROM finance_payables_documents WHERE tenant_id=$1 AND company_id=$2 AND party_key=$3 LIMIT 1",&[&s.tenant(),&company,&key]).await?.is_some() {
                return Err(invalid("base","the new vendor key collides with historical evidence; retry to allocate another identifier"));
            }
            value["id"] = json!(reserved);
            Some(reserved)
        } else {
            None
        };
        let tenant = s.tenant();
        if let Some(vendor_id) = id {
            self.update_vendor_bank_details(
                tx,
                s,
                company,
                vendor_id,
                &VendorBankDetails {
                    bank_account_number: input.bank_account_number.clone(),
                    bank_code: input.bank_code.clone(),
                },
            )
            .await?;
        }
        let id=tx.mutate(move |sql| Box::pin(async move {
            if let Some(id)=id {
                let before=store::raw(sql,Table::Vendors,tenant,company,id).await?;
                sql.execute("UPDATE finance_payables_vendors SET payment_terms_days=($4::jsonb->>'payment_terms_days')::int,payable_account_id=($4::jsonb->>'payable_account_id')::bigint,expense_account_id=($4::jsonb->>'expense_account_id')::bigint,tax_code_id=($4::jsonb->>'tax_code_id')::bigint,active=($4::jsonb->>'active')::boolean,payee_id=$4::jsonb->>'payee_id',national_id=$4::jsonb->>'national_id',updated_at=timezone('UTC',clock_timestamp()) WHERE tenant_id=$1 AND company_id=$2 AND id=$3", &[&tenant,&company,&id,&value]).await?;
                let after=store::raw(sql,Table::Vendors,tenant,company,id).await?;
                Ok((id,vec![store::update_change(Table::Vendors,id,before,after)]))
            } else {
                let id=reserved.ok_or(Error::Invalid)?;
                let row=sql.query_one("INSERT INTO finance_payables_vendors SELECT (jsonb_populate_record(NULL::finance_payables_vendors,$1::jsonb || jsonb_build_object('inserted_at',timezone('UTC',clock_timestamp()),'updated_at',timezone('UTC',clock_timestamp())))).* RETURNING to_jsonb(finance_payables_vendors)",&[&value]).await?;
                let change=bilibi_database::Change{kind:"finance.payables.vendor".into(),id,old:Value::Null,new:row.get(0)};
                Ok((id,vec![change]))
            }
        })).await?;
        let vendor = self.vendor_read_on(tx.sql(), s, company, id).await?;
        if reserved.is_some() {
            let subject = format!("vendor:{}", vendor.id);
            let key = format!(
                "{}:{company}:{}",
                crate::party_sync::VENDOR_REGISTERED,
                vendor.id
            );
            self.events
                .record(
                    tx,
                    bilibi_events::NewEvent {
                        name: crate::party_sync::VENDOR_REGISTERED,
                        subject: &subject,
                        key: &key,
                        payload: json!({
                            "company_id": company,
                            "party_kind": vendor.party.kind,
                            "party_id": vendor.party.id,
                            "code": vendor.party.code,
                            "name": vendor.party.name,
                        }),
                    },
                )
                .await
                .map_err(crate::refusal)?;
        }
        Ok(vendor)
    }
    pub(crate) async fn frozen_vendor_party(
        &self,
        c: &(impl GenericClient + Sync),
        s: &Scope,
        kind: &str,
        core_party: i64,
    ) -> Result<Value> {
        let facts = bilibi_finance_ledger::PartyLinks::new(&self.parties)
            .frozen_party(c, s, kind, core_party, "vendor_id", false)
            .await?;
        for (field, label, max) in [
            ("party_name", "name", 200),
            ("party_tax_identifier", "tax ID", 50),
            ("party_registration_identifier", "registration number", 50),
        ] {
            if facts[field]
                .as_str()
                .is_some_and(|v| v.chars().count() > max)
            {
                return Err(invalid(
                    "vendor_id",
                    format!("the party's {label} exceeds the document's {max} character limit"),
                ));
            }
        }
        Ok(facts)
    }
    pub(crate) fn billable(active: bool, party_status: &str) -> Result<()> {
        if !active {
            return Err(invalid("vendor_id", "is an inactive vendor"));
        }
        match party_status {
            "active" => Ok(()),
            "pending" => Err(invalid(
                "vendor_id",
                "is a pending company; activate it in Companies before recording a bill",
            )),
            "suspended" => Err(invalid(
                "vendor_id",
                "is a suspended company; reactivate it in Companies before recording a bill",
            )),
            "archived" => Err(invalid("vendor_id", "is an archived company")),
            _ => Err(invalid(
                "vendor_id",
                "is linked to a company that is not available",
            )),
        }
    }
}
