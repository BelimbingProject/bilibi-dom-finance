//! The elimination book facade: opening the adjustment book, keeping its
//! templates, preparing a month's entries, posting them by a second person,
//! rejecting a prepared one with a reason, and reversing a posted entry with
//! a prepared reversal. Every write is audited and authorized; an entry is
//! never edited or deleted.
use crate::elimination_defaults::TEMPLATES;
use crate::elimination_store::{self as store, BookRow, EntryRow, MemberRow, TemplateRow};
use crate::elimination_types::{
    month_start, period_key, EliminationBook, EliminationEntry, EliminationEntryLine,
    EliminationMember, EliminationTemplate, EntryFilter, EntryStatus, LineSide, NewBook, NewEntry,
    TemplateChange, TemplateLine,
};
use crate::groups::{actor, authorize};
use crate::{invalid, Consolidation, ConsolidationError, Result, APPROVE, MANAGE, VIEW};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_ledger::{dates, MinorUnits, Money};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashSet;
use tokio_postgres::GenericClient;

/// One line of an entry ready to write: the template line it came from, its
/// account and side, its amount and the member it eliminates against.
struct PreparedLine {
    template_line_id: Option<i64>,
    account_code: String,
    side: LineSide,
    amount: Money,
    counterpart: MemberRow,
}

impl Consolidation {
    fn units(minor_units: i64) -> Result<MinorUnits> {
        MinorUnits::new(minor_units).ok_or(ConsolidationError::Failed(Error::Internal))
    }

    fn money(amount: Decimal, units: MinorUnits) -> Result<Money> {
        Money::new(amount, units).map_err(|error| invalid("amount", error.to_string()))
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
        let name = text("name", &input.name, "book name", 120)?;
        let checked = self
            .currencies
            .check(tx, scope, &input.currency_code)
            .await
            .map_err(|_| ConsolidationError::Failed(Error::Internal))?;
        let (currency, minor_units) = match checked {
            Ok(currency) => (currency.code.clone(), i64::from(currency.minor_units)),
            Err(unusable) => {
                let installed = self.currencies.is_installed(tx.sql()).await?;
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
                        user,
                        impersonator,
                    )
                    .await?;
                    let mut lines = Vec::new();
                    for (index, (account, side, role)) in seed.lines.iter().enumerate() {
                        let line_id = store::insert_template_line(
                            sql,
                            tenant,
                            template_id,
                            index as i32 + 1,
                            account,
                            *side,
                            *role,
                        )
                        .await?;
                        lines.push(json!({"id": line_id, "account_code": account,
                            "side": side.as_str(), "role": role.as_str()}));
                    }
                    changes.push(Change {
                        kind: "finance.consolidation.template".into(),
                        id: template_id,
                        old: Value::Null,
                        new: json!({
                            "id": template_id, "book_id": book_id, "code": seed.code,
                            "name": seed.name, "lines": lines,
                        }),
                    });
                }
                Ok((book_id, changes))
            })
        })
        .await?;
        self.read_book(tx.sql(), tenant, group.id).await
    }

    /// Change one template's name, active switch and whole line set.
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
        let name = text("name", &input.name, "template name", 120)?;
        if input.lines.is_empty() {
            return Err(invalid("lines", "Keep at least one account line."));
        }
        let mut seen = HashSet::new();
        for change in &input.lines {
            if let Some(id) = change.line_id {
                if !old.lines.iter().any(|line| line.id == id) {
                    return Err(ConsolidationError::NotFound);
                }
                if !seen.insert(id) {
                    return Err(invalid("lines", "A template line appears twice."));
                }
            }
        }
        let mut lines = Vec::new();
        for change in &input.lines {
            let account = text("account_code", &change.account_code, "account code", 40)?;
            let role = change
                .role
                .or_else(|| {
                    change.line_id.and_then(|id| {
                        old.lines
                            .iter()
                            .find(|line| line.id == id)
                            .map(|line| line.role)
                    })
                })
                .unwrap_or(crate::LineRole::Other);
            lines.push((change.line_id, account, change.side, role));
        }
        let active = input.active;
        let (user, impersonator) = actor(scope);
        let before = template_snapshot(&old);
        let after = json!({
            "id": old.id, "book_id": old.book_id, "code": old.code, "name": name,
            "active": active,
            "lines": lines.iter().enumerate().map(|(index, (id, account, side, role))| json!({
                "id": id, "position": index + 1, "account_code": account,
                "side": side.as_str(), "role": role.as_str(),
            })).collect::<Vec<_>>(),
        });
        let template_id = old.id;
        let kept: HashSet<i64> = seen;
        tx.mutate(|sql| {
            Box::pin(async move {
                store::shift_template_lines(sql, tenant, template_id).await?;
                for (index, (id, account, side, role)) in lines.iter().enumerate() {
                    match id {
                        Some(id) => {
                            store::update_template_line(
                                sql,
                                tenant,
                                *id,
                                index as i32 + 1,
                                account,
                                *side,
                                *role,
                            )
                            .await?;
                        }
                        None => {
                            store::insert_template_line(
                                sql,
                                tenant,
                                template_id,
                                index as i32 + 1,
                                account,
                                *side,
                                *role,
                            )
                            .await?;
                        }
                    }
                }
                for line in &old.lines {
                    if !kept.contains(&line.id) {
                        store::delete_template_line(sql, tenant, line.id).await?;
                    }
                }
                store::update_template(sql, tenant, template_id, &name, active, user, impersonator)
                    .await?;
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
                    "{} already has an entry from this template.",
                    dates::month(period)
                ),
            ));
        }
        let description = text("description", &input.description, "description", 240)?;
        let units = Self::units(book.minor_units)?;
        let mut prepared = Vec::new();
        for line in &input.lines {
            let template_line = template
                .lines
                .iter()
                .find(|template_line| template_line.id == line.template_line_id)
                .ok_or_else(|| {
                    invalid(
                        "lines",
                        format!("Unknown template line {}.", line.template_line_id),
                    )
                })?;
            let member = store::member(tx.sql(), tenant, line.counterpart_member_id)
                .await?
                .filter(|member| {
                    member.group_id == book.group_id && member.company_id != book.company_id
                })
                .ok_or_else(|| {
                    invalid("counterpart", "Choose another member company of the group.")
                })?;
            let amount = match &line.amount {
                Some(text) => Money::parse(text, units).map_err(|error| {
                    invalid(
                        "amount",
                        format!("Account {} {error}.", template_line.account_code),
                    )
                })?,
                None => {
                    return Err(invalid(
                        "amount",
                        format!(
                            "Enter the amount for account {}.",
                            template_line.account_code
                        ),
                    ))
                }
            };
            if !amount.is_positive() {
                return Err(invalid("amount", "Enter an amount above zero."));
            }
            prepared.push(PreparedLine {
                template_line_id: Some(template_line.id),
                account_code: template_line.account_code.clone(),
                side: line.side.unwrap_or(template_line.side),
                amount,
                counterpart: member,
            });
        }
        balanced(&prepared)?;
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
                None,
                &prepared,
            )
            .await?;
        self.read_entry(tx.sql(), tenant, entry_id).await
    }

    /// Repeat the latest earlier month's entries into `period`, following the
    /// current templates and skipping a template that already has one there.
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
                let Some(template_line_id) = line.template_line_id else {
                    continue;
                };
                let Some(template_line) = template
                    .lines
                    .iter()
                    .find(|template_line| template_line.id == template_line_id)
                else {
                    continue;
                };
                let member = store::member(tx.sql(), tenant, line.counterpart_member_id)
                    .await?
                    .ok_or(ConsolidationError::NotFound)?;
                prepared.push(PreparedLine {
                    template_line_id: Some(template_line.id),
                    account_code: template_line.account_code.clone(),
                    side: template_line.side,
                    amount: Self::money(line.amount, units)?,
                    counterpart: member,
                });
            }
            if prepared.is_empty() {
                continue;
            }
            if let Err(error) = balanced(&prepared) {
                return Err(invalid(
                    "lines",
                    format!(
                        "Repeating “{}” does not balance after the template changed. Prepare the entry instead. {error}",
                        entry.description
                    ),
                ));
            }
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

    /// Post a prepared entry, or a prepared reversal, as a second person.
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
                match entry.status.as_str() {
                    "posted" => "This entry is already posted.",
                    "reversed" => "This entry was reversed, so it cannot be posted.",
                    "discarded" => "This entry was discarded, so it cannot be posted.",
                    _ => "Only a prepared entry can be posted.",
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
        let after = stepped(
            &before,
            json!({
                "status": "posted", "posted_by_user_id": user,
                "posted_by_impersonator_id": impersonator,
            }),
        );
        let original = entry.reversal_of_entry_id;
        let book = entry.book_id;
        tx.mutate(|sql| {
            Box::pin(async move {
                store::mark_posted(sql, tenant, entry_id, user, impersonator).await?;
                let mut changes = vec![Change {
                    kind: "finance.consolidation.entry".into(),
                    id: entry_id,
                    old: before,
                    new: after,
                }];
                if let Some(original) = original {
                    store::mark_reversed(sql, tenant, original, entry_id).await?;
                    changes.push(Change {
                        kind: "finance.consolidation.entry".into(),
                        id: original,
                        old: json!({"id": original, "book_id": book, "status": "posted"}),
                        new: json!({"id": original, "book_id": book, "status": "reversed",
                            "reversed_by_entry_id": entry_id}),
                    });
                }
                Ok(((), changes))
            })
        })
        .await?;
        self.read_entry(tx.sql(), tenant, entry_id).await
    }

    /// Prepare the reversal of a posted entry; a second person posts it.
    pub async fn reverse_entry(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        entry_id: i64,
    ) -> Result<EliminationEntry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, APPROVE, "Prepare an elimination reversal")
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
                } else if entry.status == "discarded" {
                    "This entry was discarded, so it cannot be reversed."
                } else {
                    "Only a posted entry can be reversed."
                },
            ));
        }
        if store::open_reversal(tx.sql(), tenant, entry_id)
            .await?
            .is_some()
        {
            return Err(invalid(
                "base",
                "A reversal of this entry is already prepared or posted.",
            ));
        }
        let book = store::book_by_id(tx.sql(), tenant, entry.book_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        let units = Self::units(book.minor_units)?;
        let mut prepared = Vec::new();
        for line in &entry.lines {
            let member = store::member(tx.sql(), tenant, line.counterpart_member_id)
                .await?
                .ok_or(ConsolidationError::NotFound)?;
            prepared.push(PreparedLine {
                template_line_id: line.template_line_id,
                account_code: line.account_code.clone(),
                side: line.side.opposite(),
                amount: Self::money(line.amount, units)?,
                counterpart: member,
            });
        }
        balanced(&prepared)?;
        let description: String = format!("Reversal of #{}: {}", entry.id, entry.description)
            .chars()
            .take(240)
            .collect();
        let reversal_id = self
            .insert_entry(
                tx,
                scope,
                &book,
                None,
                entry.period,
                &description,
                "prepared",
                Some(entry_id),
                None,
                &prepared,
            )
            .await?;
        self.read_entry(tx.sql(), tenant, reversal_id).await
    }

    /// Discard a prepared entry with a reason, freeing its month.
    pub async fn reject_entry(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        entry_id: i64,
        reason: &str,
    ) -> Result<EliminationEntry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_as(client, scope, APPROVE, "Discard an elimination entry")
            .await?;
        let entry = self
            .reject_entry_on(&mut tx, scope, entry_id, reason)
            .await?;
        tx.commit().await?;
        Ok(entry)
    }

    pub(crate) async fn reject_entry_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        entry_id: i64,
        reason: &str,
    ) -> Result<EliminationEntry> {
        authorize(tx.sql(), scope, APPROVE).await?;
        let tenant = scope.tenant();
        let entry = store::lock_entry(tx.sql(), tenant, entry_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        if entry.status != "prepared" {
            return Err(invalid("base", "Only a prepared entry can be discarded."));
        }
        let reason = text("reject_reason", reason, "reason", 240)?;
        let (user, impersonator) = actor(scope);
        let before = entry_snapshot(&entry);
        let after = stepped(
            &before,
            json!({"status": "discarded", "reject_reason": reason}),
        );
        tx.mutate(|sql| {
            Box::pin(async move {
                store::mark_discarded(sql, tenant, entry_id, &reason, user, impersonator).await?;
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
        posted_by: Option<i64>,
        lines: &[PreparedLine],
    ) -> Result<i64> {
        let tenant = scope.tenant();
        let (user, impersonator) = actor(scope);
        let book_id = book.id;
        let description = description.to_owned();
        let status = status.to_owned();
        let posted_impersonator = posted_by.and(impersonator);
        let lines: Vec<_> = lines
            .iter()
            .map(|line| {
                (
                    line.account_code.clone(),
                    line.side,
                    line.amount.amount(),
                    line.template_line_id,
                    line.counterpart.id,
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
                    posted_by,
                    posted_impersonator,
                )
                .await?;
                let mut saved = Vec::new();
                for (index, (account, side, amount, template_line, member)) in
                    lines.iter().enumerate()
                {
                    let line_id = store::insert_entry_line(
                        sql,
                        tenant,
                        entry_id,
                        index as i32 + 1,
                        account,
                        *side,
                        *amount,
                        *template_line,
                        *member,
                    )
                    .await?;
                    saved.push(json!({
                        "id": line_id, "account_code": account, "side": side.as_str(),
                        "amount": amount.normalize().to_string(),
                        "template_line_id": template_line,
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

fn template_view(template: TemplateRow) -> EliminationTemplate {
    EliminationTemplate {
        id: template.id,
        code: template.code,
        name: template.name,
        active: template.active,
        lines: template
            .lines
            .into_iter()
            .map(|line| TemplateLine {
                id: line.id,
                position: line.position,
                account_code: line.account_code,
                side: line.side,
                side_label: line.side.label().into(),
                role: line.role,
                role_label: line.role.label(),
            })
            .collect(),
    }
}

fn template_snapshot(template: &TemplateRow) -> Value {
    json!({
        "id": template.id, "book_id": template.book_id, "code": template.code,
        "name": template.name, "active": template.active,
        "lines": template.lines.iter().map(|line| json!({
            "id": line.id, "account_code": line.account_code, "side": line.side.as_str(),
            "role": line.role.as_str(),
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

/// The entry after a step: what the step changed over what it left alone, so
/// the audit does not read as if the rest had been cleared.
fn stepped(before: &Value, changed: Value) -> Value {
    let mut after = before.clone();
    if let (Some(after), Value::Object(changed)) = (after.as_object_mut(), changed) {
        after.extend(changed);
    }
    after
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
            template_line_id: line.template_line_id,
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
        reject_reason: entry.reject_reason,
        rejected_by: entry.rejected_by,
        rejected_by_impersonator: entry.rejected_by_impersonator,
        currency_code: entry.currency_code,
        minor_units: entry.minor_units,
        lines,
        total: total.shown(units),
        total_display: total.display(units),
    })
}

/// The debits and credits must be equal and above zero.
fn balanced(lines: &[PreparedLine]) -> Result<()> {
    let mut debits = Decimal::ZERO;
    let mut credits = Decimal::ZERO;
    for line in lines {
        match line.side {
            LineSide::Debit => debits += line.amount.amount(),
            LineSide::Credit => credits += line.amount.amount(),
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
fn text(field: &'static str, value: &str, noun: &str, limit: usize) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(invalid(field, format!("Enter the {noun}.")));
    }
    if value.chars().count() > limit {
        return Err(invalid(
            field,
            format!("Use {limit} characters or fewer for the {noun}."),
        ));
    }
    Ok(value.to_owned())
}
