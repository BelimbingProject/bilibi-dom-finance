//! Source register state is a prospective opening estimate. Historical cost,
//! dates and accumulation remain evidence; future runs start at conversion.
use crate::opening_operations::Conversion;
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Db;
use bilibi_finance_ledger::subledger::{
    self, Batch, OpeningDesk, Prepared, Reconciliation, Reviewed, Source, Subledger,
};
use bilibi_finance_ledger::OpeningContext;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) static REGISTER: Subledger = Subledger {
    module: MODULE,
    tables: "finance_fixed_assets",
    audit: "finance.fixed-assets",
    reviews: "finance.fixed_assets_reviews",
    control: None,
    already_imported: "the opening register has already been imported; the same source reference and exact CSV are required for a retry",
    other_instructions: "already identifies different correction instructions",
    mixed_headers: MIXED_HEADERS,
};
const MIXED_HEADERS: &str =
    "needs the same header as the batches already staged for this source reference";
pub(super) const CONVENTION: &str = "Source balances are frozen immediately before the conversion date. Future depreciation starts in the conversion calendar month, including a mid-month cut-off; a full first month is recognized at month-end. No daily proration or historical catch-up charge is inferred.";
pub(super) const HEADER: &[&str] = &[
    "source_id",
    "description",
    "category_revision_id",
    "acquisition_date",
    "in_service_date",
    "cost",
    "accumulated_depreciation",
    "remaining_life_months",
    "residual_value",
];
pub(super) struct PreparedRow {
    facts: Value,
    tags: Vec<LineDimensionTag>,
}
impl FixedAssets {
    pub(super) async fn opening_authorize(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        cap: &str,
    ) -> Result<()> {
        bilibi_company::authorize_work_target(c, s, company, cap)
            .await
            .map(|_| ())
            .map_err(|e| match e {
                Error::Forbidden | Error::Unauthorized => FixedAssetsError::Unauthorized,
                Error::NotFound => FixedAssetsError::CompanyNotFound,
                e => FixedAssetsError::Failed(e),
            })
    }
}

impl OpeningDesk for Conversion<'_> {
    const PAGE: &'static str = "/finance/fixed-assets/register?source=opening";
    type Records = Vec<PreparedRow>;

    async fn authorize_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
    ) -> Result<()> {
        self.lifecycle_preview_lock(c, s, company, ACQUIRE).await?;
        self.opening_authorize(c, s, company, ACQUIRE).await
    }

    async fn opening_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.opening_authorize(c, s, company, VIEW).await?;
        let categories:Vec<Value>=c.query("SELECT to_jsonb(r) || jsonb_build_object('category_name',g.name) FROM finance_fixed_assets_category_revisions r JOIN finance_fixed_assets_categories g ON g.id=r.category_id AND g.tenant_id=r.tenant_id AND g.company_id=r.company_id WHERE r.tenant_id=$1 AND r.company_id=$2 ORDER BY r.id",&[&s.tenant(),&company]).await?.iter().map(|r|r.get(0)).collect();
        let mut context = REGISTER.context(&self.ledger, c, s, company, input).await?;
        context["category_revisions"] = json!(categories);
        context["month_convention"] = json!(CONVENTION);
        context["header"] = json!(HEADER);
        Ok(context)
    }

    async fn prepare_opening_stage(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_opening(c, s, company).await?;
        let batch = Batch::read(input)?;
        let rows = &batch.rows;
        let Some(dim_codes) = rows
            .first()
            .and_then(|header| crate::opening_dims::header_dimensions(header))
        else {
            return Err(invalid("csv", crate::opening_dims::HEADER_RULE));
        };
        batch.check_rows(true)?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let context = self.ledger.opening_context_on(c, s, company).await?;
        let evidence =
            crate::opening_evidence::read(input, context.entry.entry_date, book.minor_units)?;
        let source_ids: BTreeSet<_> = rows.iter().skip(1).map(|row| row[0].trim()).collect();
        if evidence.keys().any(|id| !source_ids.contains(id.as_str())) {
            return Err(invalid(
                "source_evidence",
                "each evidence record must name an asset in this source batch",
            ));
        }
        subledger::check_currency(input, &book)?;
        let same_header = |other: &Value| {
            let header = other["csv"]
                .as_str()
                .and_then(|csv| subledger::csv_rows(csv).ok())
                .and_then(|parsed| parsed.into_iter().next());
            if header.as_ref() == rows.first() {
                Ok(())
            } else {
                Err(subledger::refuse("csv", MIXED_HEADERS))
            }
        };
        let (mut review, kept) = REGISTER
            .review_stage(c, s, company, input, &batch, same_header)
            .await?;
        if !kept {
            let catalog =
                crate::opening_dims::Catalog::load(&self.ledger, c, s, company, &dim_codes).await?;
            for (index, row) in rows.iter().enumerate().skip(1) {
                if row.len() != rows[0].len() {
                    return Err(invalid(
                        "csv",
                        format!("row {}: has the wrong number of columns", index + 1),
                    ));
                }
                let trimmed: Vec<&str> = row.iter().map(|v| v.trim()).collect();
                catalog.parse_row(index + 1, &trimmed[HEADER.len()..])?;
            }
            REGISTER
                .refuse_reconciled(c, s, company, batch.reference)
                .await?;
        }
        review["source_evidence"] = json!(evidence);
        Ok(review)
    }

    async fn prepare_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Prepared<Self::Records>> {
        self.authorize_opening(c, s, company).await?;
        let context = self.ledger.opening_context_on(c, s, company).await?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let mut evidence =
            crate::opening_evidence::read(input, context.entry.entry_date, book.minor_units)?;
        let source = Source::read(input, &book)?;
        let sent = json!(evidence);
        let same_evidence = |review: &Value| review["source_evidence"] == sent;
        if let Some(batch) = REGISTER
            .retried(c, s, company, &source, input, |_| true, same_evidence)
            .await?
        {
            return Ok(Prepared::Recorded(batch));
        }
        let replacement = REGISTER.replacement(c, s, company, input).await?;
        if let Some(id) = replacement.as_ref().and_then(|batch| batch["id"].as_i64()) {
            self.opening_dependents(c, s, company, id).await?;
        }
        let parsed = subledger::csv_rows(source.csv)?;
        let Some(dim_codes) = parsed
            .first()
            .and_then(|r| crate::opening_dims::header_dimensions(r))
        else {
            return Err(invalid("csv", crate::opening_dims::HEADER_RULE));
        };
        if !source.fits(input, parsed.len()) {
            return Err(invalid("csv", crate::opening_dims::HEADER_RULE));
        }
        let header_len = parsed[0].len();
        let catalog =
            crate::opening_dims::Catalog::load(&self.ledger, c, s, company, &dim_codes).await?;
        let chart = self.ledger.list_accounts_on(c, s, company).await?;
        let wanted: Vec<i64> = parsed
            .iter()
            .skip(1)
            .filter_map(|row| row.get(2).and_then(|id| id.trim().parse().ok()))
            .collect();
        let revisions: BTreeMap<i64, Value> = c
            .query("SELECT r.id,to_jsonb(r)||jsonb_build_object('category_name',g.name) FROM finance_fixed_assets_category_revisions r JOIN finance_fixed_assets_categories g ON g.tenant_id=r.tenant_id AND g.company_id=r.company_id AND g.id=r.category_id WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=ANY($3)", &[&s.tenant(), &company, &wanted])
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let mut seen = BTreeSet::new();
        let mut rows = vec![];
        let mut row_balances = vec![];
        let mut balances = BTreeMap::new();
        let mut roles = BTreeMap::new();
        let mut classes = BTreeMap::<(i64, i64, i64), (Money, Money)>::new();
        let mut tagged_rows = 0usize;
        for (index, row) in parsed.into_iter().enumerate().skip(1) {
            let fail = |text: &str| invalid("csv", format!("row {}: {text}", index + 1));
            if row.len() != header_len {
                return Err(fail("has the wrong number of columns"));
            }
            let row: Vec<_> = row.iter().map(|v| v.trim()).collect();
            if row[0].is_empty() || row[0].chars().count() > 200 || !seen.insert(row[0].to_owned())
            {
                return Err(fail(
                    "source_id must be unique and contain 1 to 200 characters",
                ));
            }
            if row[1].is_empty() || row[1].chars().count() > 500 {
                return Err(fail("description must contain 1 to 500 characters"));
            }
            let revision: i64 = row[2].parse().map_err(|_| {
                fail(
                    "category_revision_id must identify a category revision in the current company",
                )
            })?;
            let r = revisions
                .get(&revision)
                .ok_or_else(|| fail("category revision is not in the current company"))?;
            let acquisition: Date = row[3]
                .parse()
                .map_err(|_| fail("acquisition_date must be YYYY-MM-DD"))?;
            let service: Date = row[4]
                .parse()
                .map_err(|_| fail("in_service_date must be YYYY-MM-DD"))?;
            if acquisition.year() < 1 || service.year() < 1 {
                return Err(fail(
                    "acquisition and in-service dates must be in year 0001 or later",
                ));
            }
            if acquisition >= context.entry.entry_date
                || service < acquisition
                || service > context.entry.entry_date
            {
                return Err(fail(
                    "acquisition must precede conversion; in-service date must fall between acquisition and conversion",
                ));
            }
            let amount = |n: usize| {
                Money::parse(row[n], book.minor_units).map_err(|_| {
                    fail(
                        "cost, accumulated depreciation and residual value must use book precision",
                    )
                })
            };
            let cost = amount(5)?;
            let accumulated = amount(6)?;
            let residual = amount(8)?;
            if !cost.is_positive()
                || accumulated < Money::ZERO
                || residual < Money::ZERO
                || accumulated + residual > cost
            {
                return Err(fail(
                    "cost must be positive; accumulated depreciation and residual value must be nonnegative and together no greater than cost",
                ));
            }
            let months: i32 = row[7]
                .parse()
                .map_err(|_| fail("remaining_life_months must be 0 to 1200"))?;
            if !(0..=1200).contains(&months) {
                return Err(fail("remaining_life_months must be 0 to 1200"));
            }
            if months == 0 && accumulated + residual != cost {
                return Err(fail(
                    "zero remaining life requires carrying value to equal residual value",
                ));
            }
            use jiff::ToSpan;
            if months > 0 {
                context
                    .entry
                    .entry_date
                    .first_of_month()
                    .checked_add((months - 1).months())
                    .map_err(|_| {
                        fail("the prospective schedule exceeds the supported date range")
                    })?;
            }
            let row_dims = catalog.parse_row(index + 1, &row[HEADER.len()..])?;
            // An opening register freezes an explicit prospective straight-line estimate.
            // No historical schedule is reconstructed or caught up.
            let source_evidence = evidence.remove(row[0]).unwrap_or(Value::Null);
            let mut facts = json!({"source_id":row[0],"description":row[1],"category_revision_id":revision,"acquisition_date":acquisition.to_string(),"in_service_date":service.to_string(),"cost":cost,"accumulated_depreciation":accumulated,"remaining_life_months":months,"residual_value":residual,"carrying_value":cost-accumulated,"method":"straight_line","opening_date":context.entry.entry_date.to_string(),"category_method":r["method"],"source_evidence":source_evidence});
            if !row_dims.assignments.is_empty() {
                tagged_rows += 1;
                facts["dimensions"] = json!(row_dims.assignments);
            }
            let mut checked_accounts = Vec::new();
            let depreciable = months > 0 && accumulated + residual < cost;
            for (field, role, balance) in [
                ("cost_account_id", "cost", cost),
                (
                    "accumulated_account_id",
                    "accumulated",
                    Money::ZERO - accumulated,
                ),
            ] {
                let id = r[field].as_i64().ok_or(Error::Internal)?;
                let a = chart
                    .iter()
                    .find(|a| a.id == id && a.postable())
                    .ok_or_else(|| fail("category accounts must be active and postable"))?;
                if roles.insert(id, role).is_some_and(|old| old != role) {
                    return Err(fail(
                        "one opening account cannot represent both cost and accumulated depreciation",
                    ));
                }
                if role == "cost" || accumulated.is_positive() || depreciable {
                    checked_accounts.push(a);
                }
                let total = balances.entry(id).or_insert(Money::ZERO);
                *total = Money::new((*total + balance).amount(), book.minor_units)
                    .map_err(|e| fail(&e.to_string()))?;
                facts[field] = json!(id);
                facts[format!("{field}_code")] = json!(a.code);
            }
            if depreciable {
                let expense_id = r["expense_account_id"].as_i64().ok_or(Error::Internal)?;
                if let Some(expense) = chart.iter().find(|a| a.id == expense_id) {
                    checked_accounts.push(expense);
                }
            }
            catalog.validate_accounts(index + 1, &row_dims.tags, &checked_accounts)?;
            let cost_account_id = facts["cost_account_id"].as_i64().ok_or(Error::Invalid)?;
            let accumulated_account_id = facts["accumulated_account_id"]
                .as_i64()
                .ok_or(Error::Invalid)?;
            row_balances.push(crate::opening_dims::RowBalance {
                cost_account_id,
                accumulated_account_id,
                cost,
                accumulated,
                assignments: row_dims.assignments,
            });
            let key = (
                r["category_id"].as_i64().ok_or(Error::Invalid)?,
                cost_account_id,
                accumulated_account_id,
            );
            let totals = classes.entry(key).or_insert((Money::ZERO, Money::ZERO));
            totals.0 = Money::new((totals.0 + cost).amount(), book.minor_units)
                .map_err(|e| fail(&e.to_string()))?;
            totals.1 = Money::new((totals.1 + accumulated).amount(), book.minor_units)
                .map_err(|e| fail(&e.to_string()))?;
            rows.push(PreparedRow {
                facts,
                tags: row_dims.tags,
            });
        }
        if !evidence.is_empty() {
            return Err(invalid(
                "source_evidence",
                "each evidence record must name an asset in this source register",
            ));
        }
        let evidence =
            crate::opening_evidence::read(input, context.entry.entry_date, book.minor_units)?;
        // Class totals explain the source register; account (and dimension-split)
        // totals reconcile to the approved opening entry.
        let class_totals: Vec<Value> = classes.into_iter().map(|((category, cost_account, accumulated_account), (cost, accumulated))| json!({"category_id":category,"category_name":revisions.values().find(|r|r["category_id"]==category).map(|r|r["category_name"].clone()),"cost_account_id":cost_account,"cost_account":chart.iter().find(|a|a.id==cost_account).map(|a|format!("{} · {}",a.name,a.code)),"accumulated_account_id":accumulated_account,"accumulated_account":chart.iter().find(|a|a.id==accumulated_account).map(|a|format!("{} · {}",a.name,a.code)),"cost":cost,"accumulated_depreciation":accumulated,"carrying_value":cost-accumulated})).collect();
        let reconciliation = crate::opening_dims::reconcile(
            &context,
            book.minor_units,
            &chart,
            &balances,
            &row_balances,
        )?;
        if replacement.is_none() && c.query_opt("SELECT id FROM finance_fixed_assets_assets WHERE tenant_id=$1 AND company_id=$2 AND opening_date IS NULL LIMIT 1",&[&s.tenant(),&company]).await?.is_some() {return Err(invalid("csv","import the opening register before registering ordinary acquisitions"));}
        if let Some(old) = &replacement {
            let old_id = old["id"].as_i64().ok_or(Error::Invalid)?;
            let prior=c.query("SELECT source_facts FROM finance_fixed_assets_opening_items WHERE tenant_id=$1 AND company_id=$2 AND batch_id=$3",&[&s.tenant(),&company,&old_id]).await?;
            for row in prior {
                let facts: Value = row.get(0);
                for field in ["cost_account_id", "accumulated_account_id"] {
                    if !facts[field]
                        .as_i64()
                        .is_some_and(|id| balances.contains_key(&id))
                    {
                        return Err(invalid(
                            "csv",
                            "a correction must retain every previously recognized opening account and its balance",
                        ));
                    }
                }
            }
        }
        let approval = REGISTER.approval(c, s, company, &context, input).await?;
        let approval = self
            .ledger
            .preview_approval_on(c, s, company, &approval)
            .await?;
        let review_rows: Vec<Value> = rows.iter().map(|r| r.facts.clone()).collect();
        let review = Reviewed {
            source: &source,
            book: &book,
            opening: &context,
            input,
            approval,
        }
        .review(json!({"rows":review_rows,"tagged_rows":tagged_rows,"class_totals":class_totals,"source_evidence":evidence,"month_convention":CONVENTION,"reconciliation":reconciliation,"depreciation":"Prospective straight-line depreciation of source carrying value less residual value over the remaining useful life. A full first month is recognized at month-end, including a mid-month cut-off."}));
        // A category's accumulated account may have opened with nothing and
        // explain nothing.
        balances.retain(|id, balance| !balance.is_zero() || context.balances.contains_key(id));
        let replaced = balances.keys().copied().collect();
        Ok(Prepared::New(Box::new(Reconciliation {
            review,
            opening: context,
            records: rows,
            balances,
            replaced,
        })))
    }

    async fn record_opening(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
        opening: &OpeningContext,
        rows: Self::Records,
    ) -> Result<Value> {
        let tenant = s.tenant();
        let actor = s.user();
        let imp = s.impersonator().map(|p| p.user());
        let source = input["source_reference"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        let csv = input["csv"].clone();
        let entry = opening.entry.clone();
        tx.mutate(move |sql|Box::pin(async move {
            let (batch,change)=store::insert(sql,store::Table::OpeningBatch,json!({"tenant_id":tenant,"company_id":company,"source_reference":source,"source_csv":csv,"currency_code":entry.currency_code,"conversion_date":entry.entry_date.to_string(),"entry_id":entry.id,"entry_number":entry.entry_number,"recorded_by_user_id":actor,"recorded_by_impersonator_id":imp})).await?;
            let mut changes=vec![change];
            for row in rows {
                let facts = row.facts;
                let (asset,change)=store::insert(sql,store::Table::Asset,json!({"tenant_id":tenant,"company_id":company,"asset_number":1,"category_revision_id":facts["category_revision_id"],"description":facts["description"],"acquisition_date":facts["acquisition_date"],"in_service_date":facts["in_service_date"],"cost":facts["cost"],"residual_value":facts["residual_value"],"method":"straight_line","life_months":facts["remaining_life_months"],"entry_id":entry.id,"entry_number":entry.entry_number,"opening_date":facts["opening_date"],"opening_accumulated":facts["accumulated_depreciation"],"dimensions":row.tags,"recorded_by_user_id":actor,"recorded_by_impersonator_id":imp})).await?;
                changes.push(change);
                changes.push(store::insert(sql,store::Table::OpeningItem,json!({"tenant_id":tenant,"company_id":company,"batch_id":batch["id"],"source_id":facts["source_id"],"asset_id":asset["id"],"source_facts":facts})).await?.1);
            }
            Ok((batch,changes))
        })).await.map_err(Into::into)
    }
}

impl FixedAssets {
    /// Retain one immutable source batch. An identical retry is a no-op.
    pub async fn stage_opening_import(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, ACQUIRE, "finance.fixed-assets.opening.stage")
            .await?;
        let result = Conversion(self)
            .stage_opening_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub async fn import_opening_register(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                ACQUIRE,
                "finance.fixed-assets.opening.import",
            )
            .await?;
        let result = Conversion(self)
            .import_opening_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    async fn opening_dependents(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch: i64,
    ) -> Result<()> {
        if c.query_opt("SELECT i.id FROM finance_fixed_assets_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.batch_id=$3 AND (
 EXISTS(SELECT 1 FROM finance_fixed_assets_run_items r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.asset_id=i.asset_id AND NOT EXISTS(SELECT 1 FROM finance_fixed_assets_events e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.run_id=r.run_id AND e.action='run_reversed'))
 OR EXISTS(SELECT 1 FROM finance_fixed_assets_events e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.asset_id=i.asset_id AND e.action='disposed' AND NOT EXISTS(SELECT 1 FROM finance_fixed_assets_events r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_event_id=e.id))) LIMIT 1",&[&s.tenant(),&company,&batch]).await?.is_some() {return Err(invalid("replaces_batch_id",subledger::DEPENDENTS));}
        Ok(())
    }
}
