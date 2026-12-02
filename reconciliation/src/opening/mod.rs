//! Conversion bank items are evidence of amounts already in the opening
//! journal, never additional postings. This module owns their source and bridge
//! for both book-currency and foreign-currency bank accounts.
use crate::*;
mod matching;
use bilibi_agent_api::OperationClient;
use bilibi_database::Change;
use bilibi_finance_ledger::{EntryOwner, Money, OpeningContext};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) const HEADER: &[&str] = &["source_id", "item_date", "description", "amount"];
pub(super) const FX_HEADER: &[&str] = &[
    "source_id",
    "item_date",
    "description",
    "amount",
    "exchange_rate",
    "functional_amount",
];

pub(super) fn invalid(field: &'static str, message: impl Into<String>) -> ReconciliationError {
    ReconciliationError::Invalid(vec![FieldError::new(field, message)])
}

fn parse_optional_rate(input: &Value, field: &'static str) -> Result<Option<Decimal>> {
    match &input[field] {
        Value::Null => Ok(None),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => Ok(Some(currency::parse_rate_text(s, field)?)),
        Value::Number(n) => Ok(Some(currency::parse_rate_text(&n.to_string(), field)?)),
        _ => Err(invalid(field, "must be a positive number, like 4.50")),
    }
}

pub(super) struct Prepared {
    pub review: Value,
    context: OpeningContext,
    account_id: i64,
    ledger_account_id: i64,
    currency_code: String,
    book_currency_code: String,
    exchange_rate: Decimal,
    balance: Money,
    statement: Money,
    functional_book_balance: Money,
    functional_statement_balance: Money,
    rows: Vec<Value>,
    existing: Option<Value>,
}

impl Reconciliation {
    pub(super) async fn current_opening_bridge(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        account: i64,
    ) -> Result<Option<Value>> {
        Ok(c.query_opt("SELECT to_jsonb(b) FROM finance_reconciliation_opening_bridges b WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_opening_bridges r WHERE r.replaces_bridge_id=b.id) ORDER BY id DESC LIMIT 1", &[&s.tenant(), &company, &account]).await?.map(|r| r.get::<_, Value>(0)))
    }

    pub(super) async fn authorize_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        capability: &str,
    ) -> Result<()> {
        bilibi_company::authorize_work_target(c, s, company, capability)
            .await
            .map(|_| ())
            .map_err(refusal)
    }

    pub(super) async fn prepare_opening(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Prepared> {
        self.authorize_on(c, s, company, MANAGE_RECONCILIATIONS)
            .await?;
        let tenant = s.tenant();
        let company_row = c
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
                &[&tenant, &company],
            )
            .await?
            .ok_or(ReconciliationError::CompanyNotFound)?;
        if company_row.get::<_, String>(0) == "archived" {
            return Err(ReconciliationError::CompanyArchived);
        }
        let account_id = input["bank_account_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| invalid("bank_account_id", "choose a bank account"))?;
        let account = c
            .query_opt(
                "SELECT name,ledger_account_id,currency_code,book_currency_code,active \
                 FROM finance_reconciliation_bank_accounts \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &account_id],
            )
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        if !account.get::<_, bool>(4) {
            return Err(ReconciliationError::BankAccountInactive);
        }
        let account_name: String = account.get(0);
        let ledger_account_id: i64 = account.get(1);
        let account_currency: String = account.get(2);
        let book_currency: String = account.get(3);
        let is_foreign = account_currency != book_currency;
        let context = self.ledger.opening_context_on(c, s, company).await?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let account_units = currency::minor_units_for_op(c, &book, &account_currency).await?;
        let functional_book_balance = context
            .balances
            .get(&ledger_account_id)
            .copied()
            .ok_or_else(|| {
                invalid(
                    "bank_account_id",
                    "must be included in the approved opening balances",
                )
            })?;
        let given_currency = input["currency_code"]
            .as_str()
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_uppercase();
        if given_currency != account_currency {
            return Err(invalid(
                "currency_code",
                if is_foreign {
                    format!("must match the bank account's currency ({account_currency})")
                } else {
                    "must match the book's currency".into()
                },
            ));
        }
        let explicit_rate = parse_optional_rate(input, "exchange_rate")?;
        let exchange_rate = currency::resolve_exchange_rate_on(
            &self.ledger,
            c,
            s,
            company,
            &book,
            &account_currency,
            explicit_rate,
            context.entry.entry_date,
        )
        .await?;
        let reference = input["source_reference"].as_str().unwrap_or("").trim();
        if reference.is_empty() || reference.chars().count() > 100 || reference.contains('\0') {
            return Err(invalid(
                "source_reference",
                "must contain 1 to 100 characters without null characters",
            ));
        }
        let statement_source = input["statement_source"].as_str().unwrap_or("").trim();
        if statement_source.is_empty()
            || statement_source.chars().count() > 500
            || statement_source.contains('\0')
        {
            return Err(invalid(
                "statement_source",
                "identify the source statement in 1 to 500 characters",
            ));
        }
        let csv = input["csv"]
            .as_str()
            .ok_or_else(|| invalid("csv", "is required"))?;
        if csv.len() > 131072 || csv.contains('\0') {
            return Err(invalid(
                "csv",
                "must fit within 128 KiB and contain no null characters",
            ));
        }
        let statement = Money::parse(
            input["statement_balance"].as_str().unwrap_or(""),
            account_units,
        )
        .map_err(|e| invalid("statement_balance", e.to_string()))?;
        let replaces = input["replaces_bridge_id"].as_i64();
        let reason = input["reason"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if replaces.is_some() != reason.is_some()
            || reason.is_some_and(|r| r.chars().count() > 500 || r.contains('\0'))
        {
            return Err(invalid(
                "reason",
                "a correction needs a reason of at most 500 characters",
            ));
        }
        let existing = c
            .query_opt(
                "SELECT to_jsonb(b) FROM finance_reconciliation_opening_bridges b \
                 WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3",
                &[&tenant, &company, &reference],
            )
            .await?
            .map(|r| r.get::<_, Value>(0));
        if let Some(batch) = existing {
            let existing_amount = batch["statement_balance"]
                .to_string()
                .trim_matches('"')
                .to_owned();
            let existing_rate = batch["exchange_rate"]
                .to_string()
                .trim_matches('"')
                .parse::<Decimal>()
                .ok()
                .map(|d: Decimal| d.normalize());
            if batch["bank_account_id"] != account_id
                || batch["currency_code"].as_str() != Some(account_currency.as_str())
                || batch["source_csv"] != csv
                || batch["statement_source"] != statement_source
                || batch["replaces_bridge_id"].as_i64() != replaces
                || batch["reason"].as_str() != reason
                || Money::parse(&existing_amount, account_units).ok() != Some(statement)
                || existing_rate != Some(exchange_rate.normalize())
            {
                return Err(invalid(
                    "source_reference",
                    "already identifies different opening evidence",
                ));
            }
            return Ok(Prepared {
                review: json!({"already_imported":true,"bridge":batch,"posts":false}),
                context,
                account_id,
                ledger_account_id,
                currency_code: account_currency,
                book_currency_code: book_currency,
                exchange_rate,
                balance: Money::ZERO,
                statement,
                functional_book_balance,
                functional_statement_balance: Money::ZERO,
                rows: vec![],
                existing: Some(batch),
            });
        }
        let current = c
            .query_opt(
                "SELECT id FROM finance_reconciliation_opening_bridges b \
                 WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
                   AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_opening_bridges r WHERE r.replaces_bridge_id=b.id)",
                &[&tenant, &company, &account_id],
            )
            .await?
            .map(|r| r.get::<_, i64>(0));
        if current != replaces {
            return Err(invalid(
                "replaces_bridge_id",
                "a correction must name the current bridge; an account has only one opening bridge",
            ));
        }
        if c.query_opt("SELECT r.id FROM finance_reconciliation_reconciliations r JOIN finance_reconciliation_reconciliation_events e ON e.reconciliation_id=r.id AND e.action='finalised' WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.bank_account_id=$3 LIMIT 1", &[&tenant,&company,&account_id]).await?.is_some() {
            return Err(invalid("bank_account_id", "a finalised reconciliation prevents changing the opening bridge"));
        }
        if c.query_opt("SELECT m.id FROM finance_reconciliation_matches m JOIN finance_reconciliation_match_events e ON e.match_id=m.id AND e.action='matched' WHERE m.tenant_id=$1 AND m.company_id=$2 AND m.bank_account_id=$3 AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_match_events u WHERE u.match_id=m.id AND u.action='unmatched') LIMIT 1", &[&tenant,&company,&account_id]).await?.is_some() {
            return Err(invalid("bank_account_id", "unmatch the account before recording or correcting its opening bridge"));
        }
        if c.query_opt("SELECT id FROM finance_reconciliation_statement_lines WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 AND line_date < $4::text::date LIMIT 1", &[&tenant,&company,&account_id,&context.entry.entry_date.to_string()]).await?.is_some() {
            return Err(invalid("bank_account_id", "opening conversion must not follow an earlier statement line"));
        }
        let parsed = csv::parse(csv.as_bytes(), ",")
            .map_err(|e| invalid("csv", format!("cannot read CSV: {e:?}")))?;
        let header_cols: Option<Vec<&str>> = parsed
            .first()
            .map(|r| r.iter().map(String::as_str).collect());
        let has_fx_cols = if header_cols.as_deref() == Some(HEADER) {
            false
        } else if header_cols.as_deref() == Some(FX_HEADER) {
            true
        } else {
            return Err(invalid(
                "csv",
                "requires header source_id,item_date,description,amount (or with exchange_rate,functional_amount) and at most 500 rows",
            ));
        };
        if parsed.len() > 501 {
            return Err(invalid("csv", "must contain at most 500 rows"));
        }
        let expected_cols = if has_fx_cols { 6 } else { 4 };
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        let mut total = Money::ZERO;
        let mut functional_total = Money::ZERO;
        for (n, row) in parsed.iter().enumerate().skip(1) {
            let err = |text: &str| invalid("csv", format!("row {}: {text}", n + 1));
            if row.len() != expected_cols {
                return Err(err(if has_fx_cols {
                    "must contain six columns"
                } else {
                    "must contain four columns"
                }));
            }
            let id = row[0].trim();
            let description = row[2].trim();
            if id.is_empty() || id.chars().count() > 200 || !seen.insert(id.to_owned()) {
                return Err(err(
                    "source_id must be unique and contain 1 to 200 characters",
                ));
            }
            if description.is_empty() || description.chars().count() > 500 {
                return Err(err("description must contain 1 to 500 characters"));
            }
            let date: jiff::civil::Date = row[1]
                .trim()
                .parse()
                .map_err(|_| err("item_date must be YYYY-MM-DD"))?;
            if date > context.entry.entry_date {
                return Err(err("item_date must not be after the conversion date"));
            }
            let amount = Money::parse(&row[3], account_units)
                .map_err(|_| err("amount must use the bank account's currency precision"))?;
            if amount.is_zero() {
                return Err(err("amount must not be zero"));
            }
            let (item_rate, item_func) = if !has_fx_cols {
                if !is_foreign {
                    (Decimal::ONE, amount)
                } else {
                    let converted = currency::convert_to_functional(
                        amount.amount(),
                        exchange_rate,
                        book.minor_units,
                        "csv",
                    )
                    .map_err(|_| err("amount is out of range when converted to book currency"))?;
                    if converted.is_zero() {
                        return Err(err(
                            "amount converts to zero in the book currency at this exchange rate",
                        ));
                    }
                    (exchange_rate, converted)
                }
            } else {
                let raw_rate = row[4].trim();
                let raw_func = row[5].trim();
                let item_rate = if !is_foreign {
                    if raw_rate.is_empty() {
                        Decimal::ONE
                    } else {
                        let parsed_rate = currency::parse_rate_text(raw_rate, "exchange_rate")
                            .map_err(|_| err("exchange_rate must be 1 for book currency"))?;
                        if parsed_rate != Decimal::ONE {
                            return Err(err("exchange_rate must be 1 for book currency"));
                        }
                        Decimal::ONE
                    }
                } else if raw_rate.is_empty() {
                    exchange_rate
                } else {
                    currency::parse_rate_text(raw_rate, "exchange_rate")
                        .map_err(|_| err("exchange_rate must be a positive decimal"))?
                };
                let expected_func = if is_foreign {
                    let converted = currency::convert_to_functional(
                        amount.amount(),
                        item_rate,
                        book.minor_units,
                        "csv",
                    )
                    .map_err(|_| err("functional_amount is out of range"))?;
                    if converted.is_zero() {
                        return Err(err(
                            "amount converts to zero in the book currency at this exchange rate",
                        ));
                    }
                    converted
                } else {
                    amount
                };
                let item_func = if raw_func.is_empty() {
                    expected_func
                } else {
                    let supplied = Money::parse(raw_func, book.minor_units).map_err(|_| {
                        err("functional_amount must use the book's currency precision")
                    })?;
                    if supplied != expected_func {
                        return Err(err(&format!(
                            "functional_amount must equal amount at the exchange rate ({})",
                            expected_func.display(book.minor_units)
                        )));
                    }
                    supplied
                };
                (item_rate, item_func)
            };
            total = total + amount;
            functional_total = functional_total + item_func;
            rows.push(json!({
                "source_id": id,
                "item_date": date.to_string(),
                "description": description,
                "amount": amount,
                "exchange_rate": item_rate.normalize().to_string(),
                "functional_amount": item_func,
            }));
        }
        let (balance, functional_statement_balance, difference, functional_difference) =
            if !is_foreign {
                let diff = statement - functional_book_balance + total;
                if !diff.is_zero() {
                    return Err(invalid(
                        "csv",
                        format!(
                            "statement balance less opening book balance plus outstanding items is {}; check the source statement and items",
                            diff.display(book.minor_units)
                        ),
                    ));
                }
                (functional_book_balance, statement, diff, diff)
            } else {
                let opening_txn_balance = match input["opening_book_balance"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(raw) => Money::parse(raw, account_units)
                        .map_err(|e| invalid("opening_book_balance", e.to_string()))?,
                    None => statement + total,
                };
                let diff = statement - opening_txn_balance + total;
                if !diff.is_zero() {
                    return Err(invalid(
                        "csv",
                        format!(
                            "statement balance less opening book balance plus outstanding items is {} {account_currency}; check the source statement and items",
                            diff.display(account_units)
                        ),
                    ));
                }
                let converted_book = currency::convert_to_functional(
                    opening_txn_balance.amount(),
                    exchange_rate,
                    book.minor_units,
                    "exchange_rate",
                )?;
                if converted_book != functional_book_balance {
                    return Err(invalid(
                        "exchange_rate",
                        format!(
                            "opening bank balance {} {account_currency} at rate {} converts to {} {}, which differs from the approved opening ledger balance {} {}",
                            opening_txn_balance.display(account_units),
                            exchange_rate.normalize(),
                            converted_book.display(book.minor_units),
                            book.currency_code,
                            functional_book_balance.display(book.minor_units),
                            book.currency_code
                        ),
                    ));
                }
                let func_stmt = functional_book_balance - functional_total;
                let func_diff = func_stmt - functional_book_balance + functional_total;
                (opening_txn_balance, func_stmt, diff, func_diff)
            };
        let approval = self
            .ledger
            .preview_approval_on(
                c,
                s,
                company,
                &context.approval(MODULE, input["override_reason"].as_str().map(str::to_owned)),
            )
            .await?;
        Ok(Prepared {
            review: json!({
                "already_imported": false,
                "source_reference": reference,
                "statement_source": statement_source,
                "bank_account_id": account_id,
                "bank_account_name": account_name,
                "ledger_account_id": ledger_account_id,
                "source_trial_balance_reference": context.source_reference,
                "conversion_date": context.entry.entry_date.to_string(),
                "entry_id": context.entry.id,
                "entry_number": context.entry.entry_number,
                "currency_code": account_currency,
                "minor_units": account_units,
                "book_currency_code": book_currency,
                "book_minor_units": book.minor_units,
                "exchange_rate": exchange_rate.normalize().to_string(),
                "source_trial_balance": functional_book_balance,
                "opening_bank_balance": balance,
                "functional_book_balance": functional_book_balance,
                "statement_balance": statement,
                "functional_statement_balance": functional_statement_balance,
                "items": rows,
                "items_total": total,
                "functional_items_total": functional_total,
                "difference": difference,
                "functional_difference": functional_difference,
                "posts": false,
                "replaces_bridge_id": replaces,
                "reason": reason,
                "approval": approval,
            }),
            context,
            account_id,
            ledger_account_id,
            currency_code: account_currency,
            book_currency_code: book_currency,
            exchange_rate,
            balance,
            statement,
            functional_book_balance,
            functional_statement_balance,
            rows,
            existing: None,
        })
    }

    pub(super) async fn import_opening_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let p = self.prepare_opening(tx.sql(), s, company, input).await?;
        if let Some(existing) = p.existing {
            return Ok(existing);
        }
        self.ledger
            .check_approval(
                tx,
                s,
                company,
                &p.context
                    .approval(MODULE, input["override_reason"].as_str().map(str::to_owned)),
            )
            .await?;
        let tenant = s.tenant();
        let (actor, impersonator) = people(s);
        let source = input["source_reference"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        let statement_source = input["statement_source"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        let csv = input["csv"].as_str().unwrap_or("").to_owned();
        let replaces = input["replaces_bridge_id"].as_i64();
        let reason = input["reason"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let rows = p.rows;
        let conversion = p.context.entry.entry_date.to_string();
        let entry_id = p.context.entry.id;
        let entry_number = p.context.entry.entry_number;
        let account_id = p.account_id;
        let currency_code = p.currency_code;
        let book_currency_code = p.book_currency_code;
        let exchange_rate = p.exchange_rate;
        let statement = p.statement.amount();
        let balance = p.balance.amount();
        let func_statement = p.functional_statement_balance.amount();
        let func_balance = p.functional_book_balance.amount();
        let review = p.review;
        let audit_review = review.clone();
        let batch = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_reconciliation_opening_bridges \
                             (tenant_id,company_id,bank_account_id,currency_code,book_currency_code,\
                              exchange_rate,source_reference,statement_source,source_csv,conversion_date,\
                              statement_balance,book_balance,functional_statement_balance,functional_book_balance,\
                              opening_entry_id,opening_entry_number,item_count,replaces_bridge_id,reason,\
                              recorded_by_user_id,recorded_by_impersonator_id,review) \
                             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::text::date,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &account_id,
                                &currency_code,
                                &book_currency_code,
                                &exchange_rate,
                                &source,
                                &statement_source,
                                &csv,
                                &conversion,
                                &statement,
                                &balance,
                                &func_statement,
                                &func_balance,
                                &entry_id,
                                &entry_number,
                                &(rows.len() as i32),
                                &replaces,
                                &reason,
                                &actor,
                                &impersonator,
                                &audit_review,
                            ],
                        )
                        .await?;
                    let id: i64 = row.get(0);
                    let mut changes = vec![Change {
                        kind: "finance.reconciliation.opening_bridge".into(),
                        id,
                        old: Value::Null,
                        new: json!({
                            "company_id": company,
                            "bank_account_id": account_id,
                            "currency_code": currency_code,
                            "book_currency_code": book_currency_code,
                            "exchange_rate": exchange_rate.normalize().to_string(),
                            "source_reference": source,
                            "statement_source": statement_source,
                            "source_csv": csv,
                            "conversion_date": conversion,
                            "statement_balance": statement.to_string(),
                            "book_balance": balance.to_string(),
                            "functional_statement_balance": func_statement.to_string(),
                            "functional_book_balance": func_balance.to_string(),
                            "opening_entry_id": entry_id,
                            "opening_entry_number": entry_number,
                            "replaces_bridge_id": replaces,
                            "reason": reason,
                            "recorded_by_user_id": actor,
                            "recorded_by_impersonator_id": impersonator,
                            "review": audit_review,
                        }),
                    }];
                    let four = MinorUnits::new(4).ok_or(Error::Internal)?;
                    for item in rows {
                        let amount =
                            Money::parse(item["amount"].as_str().ok_or(Error::Invalid)?, four)
                                .map_err(|_| Error::Invalid)?;
                        let item_rate: Decimal = item["exchange_rate"]
                            .as_str()
                            .ok_or(Error::Invalid)?
                            .parse()
                            .map_err(|_| Error::Invalid)?;
                        let item_func = Money::parse(
                            item["functional_amount"].as_str().ok_or(Error::Invalid)?,
                            four,
                        )
                        .map_err(|_| Error::Invalid)?;
                        let row = sql
                            .query_one(
                                "INSERT INTO finance_reconciliation_opening_items \
                                 (tenant_id,company_id,bridge_id,source_id,item_date,description,amount,exchange_rate,functional_amount) \
                                 VALUES ($1,$2,$3,$4,$5::text::date,$6,$7,$8,$9) RETURNING id",
                                &[
                                    &tenant,
                                    &company,
                                    &id,
                                    &item["source_id"].as_str(),
                                    &item["item_date"].as_str(),
                                    &item["description"].as_str(),
                                    &amount.amount(),
                                    &item_rate,
                                    &item_func.amount(),
                                ],
                            )
                            .await?;
                        changes.push(Change {
                            kind: "finance.reconciliation.opening_item".into(),
                            id: row.get(0),
                            old: Value::Null,
                            new: json!({"company_id":company,"bridge_id":id,"source":item}),
                        });
                    }
                    Ok((id, changes))
                })
            })
            .await?;
        self.ledger
            .replace_opening_recognition_on(
                tx,
                s,
                company,
                &EntryOwner {
                    module: MODULE.into(),
                    record: format!("opening:{batch}"),
                },
                replaces.map(|id| format!("opening:{id}")).as_deref(),
                p.ledger_account_id,
                p.functional_book_balance,
            )
            .await?;
        Ok(json!({"id":batch,"review":review}))
    }
}
