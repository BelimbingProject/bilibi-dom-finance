//! The elimination book facade: opening the adjustment book, keeping its
//! templates, preparing a month's entries, posting them by a second person
//! and reversing a posted entry. Every write is audited and authorized; an
//! entry is never edited or deleted.
use crate::elimination_defaults::TEMPLATES;
use crate::elimination_store::{self as store, BookRow, EntryRow, TemplateRow};
use crate::elimination_types::{
    month_start, period_key, EliminationBook, EliminationEntry, EliminationEntryLine,
    EliminationMember, EliminationTemplate, EntryFilter, EntryStatus, LineSide, NewBook, NewEntry,
    TemplateChange, TemplateLine,
};
use crate::groups::{actor, authorize};
use crate::{invalid, Consolidation, ConsolidationError, Result, APPROVE, MANAGE, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_ledger::{dates, LedgerError, MinorUnits, Money, TotalsQuery};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, ToSpan};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

impl Consolidation {
    fn units(minor_units: i64) -> Result<MinorUnits> {
        MinorUnits::new(minor_units).ok_or(ConsolidationError::Failed(Error::Internal))
    }

    fn money(amount: Decimal, units: MinorUnits) -> Result<Money> {
        Money::new(amount, units).map_err(|_| ConsolidationError::Failed(Error::Internal))
    }

    /// The group's adjustment book with its templates and members.
    pub async fn book(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        group_id: i64,
    ) -> Result<EliminationBook> {
        let client = db.get().await.map_err(Error::from)?;
        self.book_on(&**client, scope, group_id).await
    }

    pub(crate) async fn book_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        group_id: i64,
    ) -> Result<EliminationBook> {
        authorize(client, scope, VIEW).await?;
        self.read_book(client, scope.tenant(), group_id).await
    }

    async fn read_book(
        &self,
        client: &(impl GenericClient + Sync),
        tenant: i64,
        group_id: i64,
    ) -> Result<EliminationBook> {
        let book = store::book(client, tenant, group_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        let templates = store::templates(client, tenant, book.id).await?;
        let members = store::members(client, tenant, group_id).await?;
        Ok(EliminationBook {
            id: book.id,
            group_id: book.group_id,
            group_name: book.group_name,
            company_id: book.company_id,
            company_name: book.company_name,
            name: book.name,
            currency_code: book.currency_code,
            minor_units: book.minor_units,
            templates: templates.into_iter().map(template_view).collect(),
            members: members
                .into_iter()
                .map(|member| EliminationMember {
                    member_id: member.id,
                    company_id: member.company_id,
                    company_name: member.company_name,
                    adjustment: member.adjustment,
                })
                .collect(),
        })
    }

    /// Open the group's adjustment book and prefill its nine templates.
    pub async fn open_book(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        input: &NewBook,
    ) -> Result<EliminationBook> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, MANAGE, "Open an elimination book")
            .await?;
        let book = self.open_book_on(&mut tx, scope, input).await?;
        tx.commit().await?;
        Ok(book)
    }

    pub(crate) async fn open_book_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &NewBook,
    ) -> Result<EliminationBook> {
        authorize(tx.sql(), scope, MANAGE).await?;
        let tenant = scope.tenant();
        let group = crate::store::group(tx.sql(), tenant, input.group_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        if !crate::store::lock_group(tx.sql(), tenant, group.id).await? {
            return Err(ConsolidationError::NotFound);
        }
        if store::book(tx.sql(), tenant, group.id).await?.is_some() {
            return Err(invalid(
                "group_id",
                "This group already has an adjustment book.",
            ));
        }
        let adjustment = group.adjustment_company_id.ok_or_else(|| {
            invalid(
                "group_id",
                "Flag one member as the adjustment company before opening its adjustment book.",
            )
        })?;
        let name = text("name", &input.name, "book name")?;
        let checked = self
            .currencies
            .check(tx, scope, &input.currency_code)
            .await
            .map_err(|_| ConsolidationError::Failed(Error::Internal))?;
        let (currency, minor_units) = match checked {
            Ok(currency) => (currency.code.clone(), i64::from(currency.minor_units)),
            Err(unusable) => {
                let installed = tx
                    .sql()
                    .query_opt("SELECT 1 FROM currencies LIMIT 1", &[])
                    .await
                    .map_err(Error::from)?
                    .is_some();
                if installed {
                    return Err(invalid("currency_code", unusable.message()));
                }
                let code = input.currency_code.trim().to_ascii_uppercase();
                if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_uppercase()) {
                    return Err(invalid(
                        "currency_code",
                        "Enter a three-letter currency code, like MYR.",
                    ));
                }
                let units = input.minor_units.ok_or_else(|| {
                    invalid(
                        "minor_units",
                        "Enter the currency's decimal places, 0 to 4.",
                    )
                })?;
                if !(0..=4).contains(&units) {
                    return Err(invalid("minor_units", "Enter 0 to 4 decimal places."));
                }
                (code, units)
            }
        };
        let (user, impersonator) = actor(scope);
        let book_name = name.clone();

        tx.mutate(|sql| {
            Box::pin(async move {
                let book_id = store::insert_book(
                    sql,
                    tenant,
                    group.id,
                    adjustment,
                    &book_name,
                    &currency,
                    minor_units,
                    user,
                    impersonator,
                )
                .await?;
                let mut changes = vec![Change {
                    kind: "finance.consolidation.book".into(),
                    id: book_id,
                    old: Value::Null,
                    new: json!({
                        "id": book_id, "group_id": group.id, "company_id": adjustment,
                        "name": book_name, "currency_code": currency,
                        "minor_units": minor_units,
                    }),
                }];
                for seed in TEMPLATES {
                    let template_id = store::insert_template(
                        sql,
                        tenant,
                        book_id,
                        seed.code,
                        seed.name,
                        seed.pull_balances,
                        user,
                        impersonator,
                    )
                    .await?;
                    let mut lines = Vec::new();
                    for (index, (account, side)) in seed.lines.iter().enumerate() {
                        let line_id = store::insert_template_line(
                            sql,
                            tenant,
                            template_id,
                            index as i32 + 1,
                            account,
                            *side,
                        )
                        .await?;
                        lines.push(
                            json!({"id": line_id, "account_code": account, "side": side.as_str()}),
                        );
                    }
                    changes.push(Change {
                        kind: "finance.consolidation.template".into(),
                        id: template_id,
                        old: Value::Null,
                        new: json!({
                            "id": template_id, "book_id": book_id, "code": seed.code,
                            "name": seed.name, "pull_balances": seed.pull_balances,
                            "lines": lines,
                        }),
                    });
                }
                Ok((book_id, changes))
            })
        })
        .await?;
        self.read_book(tx.sql(), tenant, group.id).await
    }

    /// Change one template's name, switches and account pairs.
    pub async fn change_template(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        input: &TemplateChange,
    ) -> Result<EliminationTemplate> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, MANAGE, "Change an elimination template")
            .await?;
        let template = self.change_template_on(&mut tx, scope, input).await?;
        tx.commit().await?;
        Ok(template)
    }

    pub(crate) async fn change_template_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &TemplateChange,
    ) -> Result<EliminationTemplate> {
        authorize(tx.sql(), scope, MANAGE).await?;
        let tenant = scope.tenant();
        let old = store::lock_template(tx.sql(), tenant, input.template_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        store::lock_book_by_id(tx.sql(), tenant, old.book_id).await?;
        let name = text("name", &input.name, "template name")?;
        if input.lines.is_empty() {
            return Err(invalid("lines", "Keep at least one account line."));
        }
        let mut lines = Vec::new();
        for change in &input.lines {
            let current = old
                .lines
                .iter()
                .find(|line| line.id == change.line_id)
                .ok_or(ConsolidationError::NotFound)?;
            let account = text("account_code", &change.account_code, "account code")?;
            lines.push((current.clone(), account, change.side));
        }
        let (user, impersonator) = actor(scope);
        let active = input.active;
        let pull_balances = input.pull_balances;
        let before = template_snapshot(&old);
        let after = json!({
            "id": old.id, "book_id": old.book_id, "code": old.code, "name": name,
            "active": input.active, "pull_balances": input.pull_balances,
            "lines": lines.iter().map(|(line, account, side)| json!({
                "id": line.id, "account_code": account, "side": side.as_str(),
            })).collect::<Vec<_>>(),
        });
        let template_id = old.id;
        tx.mutate(|sql| {
            Box::pin(async move {
                store::update_template(
                    sql,
                    tenant,
                    template_id,
                    &name,
                    active,
                    pull_balances,
                    user,
                    impersonator,
                )
                .await?;
                for (line, account, side) in &lines {
                    store::update_template_line(sql, tenant, line.id, account, *side).await?;
                }
                let change = Change {
                    kind: "finance.consolidation.template".into(),
                    id: template_id,
                    old: before,
                    new: after,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        store::template(tx.sql(), tenant, template_id)
            .await?
            .map(template_view)
            .ok_or(ConsolidationError::NotFound)
    }

    /// Prepare one entry from a template for a month.
    pub async fn prepare_entry(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        input: &NewEntry,
    ) -> Result<EliminationEntry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, MANAGE, "Prepare an elimination entry")
            .await?;
        let entry = self.prepare_entry_on(&mut tx, scope, input).await?;
        tx.commit().await?;
        Ok(entry)
    }

    pub(crate) async fn prepare_entry_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &NewEntry,
    ) -> Result<EliminationEntry> {
        authorize(tx.sql(), scope, MANAGE).await?;
        let tenant = scope.tenant();
        let book = store::lock_book(tx.sql(), tenant, input.group_id)
            .await?
            .ok_or_else(|| invalid("group_id", "Open the group's adjustment book first."))?;
        let template = store::template(tx.sql(), tenant, input.template_id)
            .await?
            .filter(|template| template.book_id == book.id)
            .ok_or(ConsolidationError::NotFound)?;
        if !template.active {
            return Err(invalid("template_id", "This template is turned off."));
        }
        let period = month_start(input.period);
        if store::entry_of_month(tx.sql(), book.id, template.id, period)
            .await?
            .is_some()
        {
            return Err(invalid(
                "period",
                format!(
                    "{} already has an entry from this template. Reverse it to correct it.",
                    dates::month(period)
                ),
            ));
        }
        let description = text("description", &input.description, "description")?;
        let units = Self::units(book.minor_units)?;
        let mut prepared = Vec::new();
        for line in &template.lines {
            let given = input
                .lines
                .iter()
                .find(|given| given.template_line_id == line.id)
                .ok_or_else(|| invalid("lines", "Fill every line of the template."))?;
            let member = store::member(tx.sql(), tenant, given.counterpart_member_id)
                .await?
                .filter(|member| {
                    member.group_id == book.group_id && member.company_id != book.company_id
                })
                .ok_or_else(|| {
                    invalid("counterpart", "Choose another member company of the group.")
                })?;
            let amount = match given.amount {
                Some(amount) => Self::money(amount, units)?,
                None if template.pull_balances => {
                    self.balance_of(
                        tx.sql(),
                        scope,
                        &member.company_name,
                        member.company_id,
                        &line.account_code,
                        line.side,
                        period,
                        units,
                    )
                    .await?
                }
                None => {
                    return Err(invalid(
                        "amount",
                        format!("Enter the amount for account {}.", line.account_code),
                    ))
                }
            };
            if !amount.is_positive() {
                return Err(invalid("amount", "Enter an amount above zero."));
            }
            prepared.push((
                TemplateLineView {
                    account_code: line.account_code.clone(),
                    side: line.side,
                },
                member,
                amount,
            ));
        }
        balanced(&prepared, units)?;
        let entry_id = self
            .insert_entry(
                tx,
                scope,
                &book,
                Some(template.id),
                period,
                &description,
                "prepared",
                None,
                &prepared,
            )
            .await?;
        self.read_entry(tx.sql(), tenant, entry_id).await
    }

    /// Repeat the latest earlier month's entries into `period`, skipping a
    /// template that already has one there.
    pub async fn repeat_month(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        group_id: i64,
        period: Date,
    ) -> Result<Vec<EliminationEntry>> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, MANAGE, "Repeat a month of eliminations")
            .await?;
        let entries = self
            .repeat_month_on(&mut tx, scope, group_id, period)
            .await?;
        tx.commit().await?;
        Ok(entries)
    }

    pub(crate) async fn repeat_month_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        group_id: i64,
        period: Date,
    ) -> Result<Vec<EliminationEntry>> {
        authorize(tx.sql(), scope, MANAGE).await?;
        let tenant = scope.tenant();
        let book = store::lock_book(tx.sql(), tenant, group_id)
            .await?
            .ok_or_else(|| invalid("group_id", "Open the group's adjustment book first."))?;
        let period = month_start(period);
        let source = store::latest_period_before(tx.sql(), book.id, period)
            .await?
            .ok_or_else(|| invalid("period", "There is no earlier month to repeat."))?;
        let source_entries = store::entries_of_month(tx.sql(), tenant, book.id, source).await?;
        let units = Self::units(book.minor_units)?;
        let mut created = Vec::new();
        for entry in &source_entries {
            let Some(template_id) = entry.template_id else {
                continue;
            };
            let Some(template) = store::template(tx.sql(), tenant, template_id).await? else {
                continue;
            };
            if !template.active {
                continue;
            }
            if store::entry_of_month(tx.sql(), book.id, template.id, period)
                .await?
                .is_some()
            {
                continue;
            }
            let mut prepared = Vec::new();
            for line in &entry.lines {
                let member = store::member(tx.sql(), tenant, line.counterpart_member_id)
                    .await?
                    .ok_or(ConsolidationError::NotFound)?;
                let amount = if template.pull_balances {
                    self.balance_of(
                        tx.sql(),
                        scope,
                        &member.company_name,
                        member.company_id,
                        &line.account_code,
                        line.side,
                        period,
                        units,
                    )
                    .await?
                } else {
                    Self::money(line.amount, units)?
                };
                if !amount.is_positive() {
                    continue;
                }
                prepared.push((
                    TemplateLineView {
                        account_code: line.account_code.clone(),
                        side: line.side,
                    },
                    member,
                    amount,
                ));
            }
            if prepared.is_empty() {
                continue;
            }
            balanced(&prepared, units)?;
            let id = self
                .insert_entry(
                    tx,
                    scope,
                    &book,
                    Some(template.id),
                    period,
                    &entry.description,
                    "prepared",
                    None,
                    &prepared,
                )
                .await?;
            created.push(self.read_entry(tx.sql(), tenant, id).await?);
        }
        if created.is_empty() {
            return Err(invalid(
                "period",
                format!(
                    "{} already has every active template's entry, or nothing was left to repeat.",
                    dates::month(period)
                ),
            ));
        }
        Ok(created)
    }

    /// Post a prepared entry as a second person.
    pub async fn post_entry(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        entry_id: i64,
    ) -> Result<EliminationEntry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, APPROVE, "Post an elimination entry")
            .await?;
        let entry = self.post_entry_on(&mut tx, scope, entry_id).await?;
        tx.commit().await?;
        Ok(entry)
    }

    pub(crate) async fn post_entry_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        entry_id: i64,
    ) -> Result<EliminationEntry> {
        authorize(tx.sql(), scope, APPROVE).await?;
        let tenant = scope.tenant();
        let entry = store::lock_entry(tx.sql(), tenant, entry_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        if entry.status != "prepared" {
            return Err(invalid(
                "base",
                if entry.status == "posted" {
                    "This entry is already posted."
                } else {
                    "This entry was reversed, so it cannot be posted."
                },
            ));
        }
        let (user, impersonator) = actor(scope);
        if same_person(
            user,
            impersonator,
            entry.prepared_by,
            entry.prepared_by_impersonator,
        ) {
            return Err(invalid(
                "base",
                "A second person must post this entry: you prepared it.",
            ));
        }
        let before = entry_snapshot(&entry);
        let after = json!({
            "id": entry.id, "status": "posted", "posted_by_user_id": user,
            "posted_by_impersonator_id": impersonator,
        });
        tx.mutate(|sql| {
            Box::pin(async move {
                store::mark_posted(sql, tenant, entry_id, user, impersonator).await?;
                let change = Change {
                    kind: "finance.consolidation.entry".into(),
                    id: entry_id,
                    old: before,
                    new: after,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        self.read_entry(tx.sql(), tenant, entry_id).await
    }

    /// Reverse a posted entry with an entry of its own; neither is deleted.
    pub async fn reverse_entry(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        entry_id: i64,
    ) -> Result<EliminationEntry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, APPROVE, "Reverse an elimination entry")
            .await?;
        let entry = self.reverse_entry_on(&mut tx, scope, entry_id).await?;
        tx.commit().await?;
        Ok(entry)
    }

    pub(crate) async fn reverse_entry_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        entry_id: i64,
    ) -> Result<EliminationEntry> {
        authorize(tx.sql(), scope, APPROVE).await?;
        let tenant = scope.tenant();
        let entry = store::lock_entry(tx.sql(), tenant, entry_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        if entry.status != "posted" {
            return Err(invalid(
                "base",
                if entry.status == "reversed" {
                    "This entry is already reversed."
                } else {
                    "Only a posted entry can be reversed."
                },
            ));
        }
        let (user, impersonator) = actor(scope);
        let book = store::book_by_id(tx.sql(), tenant, entry.book_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        let units = Self::units(book.minor_units)?;
        let mirrored: Vec<_> = entry
            .lines
            .iter()
            .map(|line| {
                let member = crate::elimination_store::MemberRow {
                    id: line.counterpart_member_id,
                    group_id: book.group_id,
                    company_id: line.counterpart_company_id,
                    company_name: line.counterpart_company_name.clone(),
                    adjustment: false,
                };
                let template_line = TemplateLineView {
                    account_code: line.account_code.clone(),
                    side: line.side.opposite(),
                };
                Ok((template_line, member, Self::money(line.amount, units)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let description = format!("Reversal of #{}: {}", entry.id, entry.description);
        let description: String = description.chars().take(240).collect();
        let before = entry_snapshot(&entry);
        let period = entry.period;
        let book_id = entry.book_id;
        let before_for_new = before.clone();
        let reversal_id = tx
            .mutate(|sql| {
                Box::pin(async move {
                    let reversal_id = store::insert_entry(
                        sql,
                        tenant,
                        book_id,
                        None,
                        period,
                        &description,
                        "posted",
                        Some(entry_id),
                        user,
                        impersonator,
                        Some(user),
                        impersonator,
                    )
                    .await?;
                    for (index, (line, member, amount)) in mirrored.iter().enumerate() {
                        store::insert_entry_line(
                            sql,
                            tenant,
                            reversal_id,
                            index as i32 + 1,
                            &line.account_code,
                            line.side,
                            amount.amount(),
                            member.id,
                        )
                        .await?;
                    }
                    store::mark_reversed(sql, tenant, entry_id, reversal_id).await?;
                    let changes = vec![
                        Change {
                            kind: "finance.consolidation.entry".into(),
                            id: reversal_id,
                            old: Value::Null,
                            new: json!({
                                "id": reversal_id, "book_id": book_id, "period": period_key(period),
                                "description": description, "status": "posted",
                                "reversal_of_entry_id": entry_id,
                            }),
                        },
                        Change {
                            kind: "finance.consolidation.entry".into(),
                            id: entry_id,
                            old: before_for_new,
                            new: json!({"id": entry_id, "status": "reversed", "reversed_by_entry_id": reversal_id}),
                        },
                    ];
                    Ok((reversal_id, changes))
                })
            })
            .await?;
        self.read_entry(tx.sql(), tenant, reversal_id).await
    }

    /// Entries of a group, newest month first, narrowed by period, counterpart
    /// and status.
    pub async fn list_entries(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        filter: &EntryFilter,
    ) -> Result<Vec<EliminationEntry>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_entries_on(&**client, scope, filter).await
    }

    pub(crate) async fn list_entries_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        filter: &EntryFilter,
    ) -> Result<Vec<EliminationEntry>> {
        authorize(client, scope, VIEW).await?;
        let rows = store::entries(client, scope.tenant(), filter).await?;
        rows.into_iter().map(entry_view).collect()
    }

    async fn read_entry(
        &self,
        client: &(impl GenericClient + Sync),
        tenant: i64,
        id: i64,
    ) -> Result<EliminationEntry> {
        store::entry(client, tenant, id)
            .await?
            .ok_or(ConsolidationError::NotFound)
            .and_then(entry_view)
    }

    /// One line's amount from a member's balance on the account for the month,
    /// on the side the elimination needs.
    #[allow(clippy::too_many_arguments)]
    async fn balance_of(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_name: &str,
        company_id: i64,
        account_code: &str,
        side: LineSide,
        period: Date,
        units: MinorUnits,
    ) -> Result<Money> {
        let end = period
            .checked_add(1.months())
            .ok()
            .and_then(|next| next.yesterday().ok())
            .ok_or_else(|| ConsolidationError::Failed(Error::Internal))?;
        let ledger = self.ledger()?;
        let totals = ledger
            .account_totals_on(
                client,
                scope,
                company_id,
                &TotalsQuery {
                    from: Some(period),
                    to: Some(end),
                    ..TotalsQuery::default()
                },
            )
            .await
            .map_err(|error| match error {
                LedgerError::Unauthorized | LedgerError::CompanyNotFound => invalid(
                    "amount",
                    format!("Enter the amount: you cannot read {company_name}'s ledger."),
                ),
                LedgerError::BookNotOpen => invalid(
                    "amount",
                    format!("Open {company_name}'s ledger book first, or enter the amount."),
                ),
                _ => ConsolidationError::Failed(Error::Internal),
            })?;
        let net = totals
            .rows
            .iter()
            .find(|row| row.account.code == account_code)
            .map(|row| row.debits.amount() - row.credits.amount())
            .unwrap_or(Decimal::ZERO);
        let amount = match side {
            LineSide::Debit => -net,
            LineSide::Credit => net,
        };
        if amount <= Decimal::ZERO {
            return Err(invalid(
                "amount",
                format!(
                    "{company_name} has no {} balance on account {account_code} in {}. Enter the amount.",
                    side.label().to_lowercase(),
                    dates::month(period)
                ),
            ));
        }
        Self::money(amount, units)
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_entry(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        book: &BookRow,
        template_id: Option<i64>,
        period: Date,
        description: &str,
        status: &str,
        reversal_of: Option<i64>,
        lines: &[(TemplateLineView, crate::elimination_store::MemberRow, Money)],
    ) -> Result<i64> {
        let tenant = scope.tenant();
        let (user, impersonator) = actor(scope);
        let book_id = book.id;
        let description = description.to_owned();
        let status = status.to_owned();
        let lines: Vec<_> = lines
            .iter()
            .map(|(line, member, amount)| {
                (
                    line.account_code.clone(),
                    line.side,
                    amount.amount(),
                    member.id,
                )
            })
            .collect();
        tx.mutate(|sql| {
            Box::pin(async move {
                let entry_id = store::insert_entry(
                    sql,
                    tenant,
                    book_id,
                    template_id,
                    period,
                    &description,
                    &status,
                    reversal_of,
                    user,
                    impersonator,
                    None,
                    None,
                )
                .await?;
                let mut saved = Vec::new();
                for (index, (account, side, amount, member)) in lines.iter().enumerate() {
                    let line_id = store::insert_entry_line(
                        sql,
                        tenant,
                        entry_id,
                        index as i32 + 1,
                        account,
                        *side,
                        *amount,
                        *member,
                    )
                    .await?;
                    saved.push(json!({
                        "id": line_id, "account_code": account, "side": side.as_str(),
                        "amount": amount.normalize().to_string(),
                        "counterpart_member_id": member,
                    }));
                }
                let change = Change {
                    kind: "finance.consolidation.entry".into(),
                    id: entry_id,
                    old: Value::Null,
                    new: json!({
                        "id": entry_id, "book_id": book_id, "template_id": template_id,
                        "period": period_key(period), "description": description,
                        "status": status, "lines": saved,
                    }),
                };
                Ok((entry_id, vec![change]))
            })
        })
        .await
        .map_err(ConsolidationError::from)
    }

    fn ledger(&self) -> Result<&bilibi_finance_ledger::Ledger> {
        Ok(&self.ledger)
    }

    pub(crate) fn currencies(&self) -> &bilibi_currency::Currencies {
        &self.currencies
    }

    pub(crate) async fn write_as<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        capability: &str,
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        authorize(&*client, scope, capability).await?;
        let tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        authorize(tx.sql(), scope, capability).await?;
        Ok(tx)
    }
}

/// A template line's account and side, as an entry needs them.
#[derive(Clone, Debug)]
pub(crate) struct TemplateLineView {
    pub account_code: String,
    pub side: LineSide,
}

fn template_view(template: TemplateRow) -> EliminationTemplate {
    EliminationTemplate {
        id: template.id,
        code: template.code,
        name: template.name,
        active: template.active,
        pull_balances: template.pull_balances,
        lines: template
            .lines
            .into_iter()
            .map(|line| TemplateLine {
                id: line.id,
                position: line.position,
                account_code: line.account_code,
                side: line.side,
                side_label: line.side.label().into(),
            })
            .collect(),
    }
}

fn template_snapshot(template: &TemplateRow) -> Value {
    json!({
        "id": template.id, "book_id": template.book_id, "code": template.code,
        "name": template.name, "active": template.active,
        "pull_balances": template.pull_balances,
        "lines": template.lines.iter().map(|line| json!({
            "id": line.id, "account_code": line.account_code, "side": line.side.as_str(),
        })).collect::<Vec<_>>(),
    })
}

fn entry_snapshot(entry: &EntryRow) -> Value {
    json!({
        "id": entry.id, "book_id": entry.book_id, "status": entry.status,
        "period": period_key(entry.period), "description": entry.description,
        "reversed_by_entry_id": entry.reversed_by_entry_id,
    })
}

fn entry_view(entry: EntryRow) -> Result<EliminationEntry> {
    let units = Consolidation::units(entry.minor_units)?;
    let mut total = Decimal::ZERO;
    let mut lines = Vec::new();
    for line in &entry.lines {
        let money = Consolidation::money(line.amount, units)?;
        if line.side == LineSide::Debit {
            total += money.amount();
        }
        lines.push(EliminationEntryLine {
            id: line.id,
            position: line.position,
            account_code: line.account_code.clone(),
            side: line.side,
            side_label: line.side.label().into(),
            amount: money.shown(units),
            amount_display: money.display(units),
            counterpart_member_id: line.counterpart_member_id,
            counterpart_company_id: line.counterpart_company_id,
            counterpart_company_name: line.counterpart_company_name.clone(),
        });
    }
    let total = Consolidation::money(total, units)?;
    let status =
        EntryStatus::parse(&entry.status).ok_or(ConsolidationError::Failed(Error::Internal))?;
    Ok(EliminationEntry {
        id: entry.id,
        book_id: entry.book_id,
        group_id: entry.group_id,
        template_id: entry.template_id,
        template_name: entry.template_name.unwrap_or_else(|| "Reversal".into()),
        period: period_key(entry.period),
        period_text: dates::month(entry.period),
        description: entry.description,
        status,
        status_label: status.label().into(),
        reversal_of_entry_id: entry.reversal_of_entry_id,
        reversed_by_entry_id: entry.reversed_by_entry_id,
        prepared_by: entry.prepared_by,
        prepared_by_impersonator: entry.prepared_by_impersonator,
        posted_by: entry.posted_by,
        posted_by_impersonator: entry.posted_by_impersonator,
        currency_code: entry.currency_code,
        minor_units: entry.minor_units,
        lines,
        total: total.shown(units),
        total_display: total.display(units),
    })
}

/// The debits and credits must be equal and above zero.
fn balanced(
    lines: &[(TemplateLineView, crate::elimination_store::MemberRow, Money)],
    _units: MinorUnits,
) -> Result<()> {
    let mut debits = Decimal::ZERO;
    let mut credits = Decimal::ZERO;
    for (line, _, amount) in lines {
        match line.side {
            LineSide::Debit => debits += amount.amount(),
            LineSide::Credit => credits += amount.amount(),
        }
    }
    if debits != credits {
        return Err(invalid(
            "lines",
            format!(
                "The entry does not balance: debits {} and credits {}.",
                debits.normalize(),
                credits.normalize()
            ),
        ));
    }
    if debits == Decimal::ZERO {
        return Err(invalid("lines", "Enter an amount on at least one line."));
    }
    Ok(())
}

/// Whether two actors are the same person, counting impersonation both ways.
fn same_person(
    user: i64,
    impersonator: Option<i64>,
    other: i64,
    other_impersonator: Option<i64>,
) -> bool {
    let mut mine = vec![user];
    mine.extend(impersonator);
    let mut theirs = vec![other];
    theirs.extend(other_impersonator);
    mine.iter().any(|id| theirs.contains(id))
}

/// A trimmed text field within its length, or the field's refusal.
fn text(field: &'static str, value: &str, noun: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(invalid(field, format!("Enter the {noun}.")));
    }
    let limit = if field == "account_code" { 40 } else { 240 };
    if value.chars().count() > limit {
        return Err(invalid(
            field,
            format!("Use {limit} characters or fewer for the {noun}."),
        ));
    }
    Ok(value.to_owned())
}
