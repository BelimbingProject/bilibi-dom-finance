# Receivables

All operations take `company_id`; identity and tenant come from the credential. Use `/api/v1` or MCP to search, describe and read. Before a write, run the dry check, show the review, get explicit approval, then commit the exact ordered inputs. Never call a write directly.

1. Through `finance.ledger`, open the book, create accounts and open a fiscal year. New books use controlled bookkeeping; closed or missing periods refuse posting.
2. `setup.configure` sets default receivable (asset), income, optional `customer_deposit_account_id` (liability), `cash_discount_account_id`, `realized_fx_gain_account_id`, `realized_fx_loss_account_id` accounts, and `auto_issue_delivery_invoices` (boolean, default false: issue delivery invoices automatically vs drafts). Deposit accounts are refused as receivables control; omitted fields stay unchanged. `setup.get` returns null before setup; `setup.changes` reads history.
3. Create `invoice`, `credit_note` and `payment` series (unique code/prefix; prefix defaults to empty, width to 1, active to true). Only name/active may change. Numbers start at 1 on issue/payment.
4. `tax_code.create` takes an exact percentage string (at most 4 decimals) and an active liability account. Code and rate are immutable; update name/account/active only.
5. `customer.create` takes terms, optional `cash_discount_term_id`, availability and one of `record_kind` (`company`/`person`) + `record_id`, `new_company`, or `new_person`. Core owns the code; Company duplicates show under `changes.target.creation` (`new_company.create_anyway: {candidate_ids, reason}`). `customer.update` changes terms, `cash_discount_term_id`/`clear_cash_discount_term` and availability. Issuing requires an active customer and Core party.
6. `draft.create` takes kind, series, customer and optional `currency_code`, `rate_type`, `exchange_rate`, dates, description, lines and `cash_discount_term_id`. Foreign currencies take `rate_type` (default `spot`) or positive `exchange_rate` override (book currency requires `1`). Credit notes require `credited_document_id` and refuse cash discount terms. Lines take description, positive quantity, nonnegative unit price (`<= 4` decimals), optional income account, tax code and `tariff_code` (at most 32 characters).
7. `draft.update` preserves kind. Omit `lines` to keep snapshots, pass an array to replace, or `[]` to clear. Optional line `dimensions` take one active value per dimension (checked at posting). Empty date/description clears it. `draft.discard` retains the record without posting.
8. `document.issue` posts functional accounting (resolving `rate_type` on issue date if no `exchange_rate` is saved, plus realized FX on credit notes) using frozen party facts and dated billing address. Requires lines and positive total; undated drafts use today (`changes.after.issue_date`). Issued documents are immutable; correct with a credit note.
9. `payment.record` takes series/customer/date, optional `currency_code` + (`rate_type`/`exchange_rate`), net cash `amount`, active asset deposit account (never receivables control) and nonempty same-currency `allocations` (`{document_id, amount}`, optional `apply_cash_discount`, `cash_discount_term_id`, `discount_amount`), clearing functional balances and realizing FX.
10. `payment.reverse` takes payment ID, reversal date on/after payment and reason; it posts the mirror once and restores balances without setup/ledger-view authority.

Setup/tax/draft writes require ledger view. Issue/payment also require ledger entries.post; issuing needs Companies (or People) view and Addresses view. Customer create/link needs Companies view. Series changes and draft discard need only their own permission; reads need receivables view. Archived companies are read-only. Issue refreshes source retention; missing source view appears in `retention_refresh` without blocking issue.

Previews reserve nothing and write no business, audit or retention rows. Use separate plans for dependent steps, two issues on one series, or settlements on one invoice. Independent steps may share a plan. Failed identities may skip, never business series numbers.

Amounts, rates and quantities are decimal strings; dates are ISO `YYYY-MM-DD`. Unknown/immutable fields, numeric decimals and null are refused. Series, tax codes and cash discount terms use `page_size` (1–100) and `after_code`; other lists use exclusive `after` IDs. Dated reads on `document.get` need `as_of` with all three pins (`through_entry_number`, `through_opening_batch_id`, `through_settlement_number`) or none. `aging.get` and `control.tie_out` return their complete pins and aggregate functional book-currency totals alongside per-document transaction figures. Committed results contain `record` and `path`.

## Early-payment cash discounts

Manage discount terms with `cash_discount.list`, `cash_discount.create` (`code`, `name`, `discount_days`, decimal `rate` in `(0, 100)`, optional income/expense `account_id`) and `cash_discount.update` (`name`, `account_id` or `clear_account: true`, `active`). Configure `cash_discount_account_id` in `setup.configure` when terms omit their own account. On `payment.record`, `apply_cash_discount: true` or `cash_discount_term_id` applies an active term within `issue_date + discount_days`; `discount_amount` sets an explicit rebate within the term's half-up maximum (rounded in transaction currency). When `finance/einvoice` is mounted and the actor can issue e-invoices, `payment.record` stages a Type `02` Credit Note per discounted validated e-invoice allocation and `payment.reverse` stages Type `03` Debit Notes (`payment.get` includes `fiscal_credit_note` and `fiscal_debit_note` per allocation); review `changes.facts.fiscal_notes` / `changes.fiscal_notes` before commit. Follow discounted settlements with `cash_discount.settlements` or stage pending fiscal notes idempotently with `finance.einvoice.settlement_note.stage`.

## Customer prepayment deposits

Use `prepayment.record` (`customer_id`, `deposit_date`, `amount`, `deposit_account_id`, optional `currency_code`, `rate_type`/`exchange_rate`, `prepayment_account_id`, `reference`, `description`) to post cash before an invoice exists. Read open deposits with `prepayment.open_summary`, `prepayment.list` and `prepayment.get`. Allocate with `prepayment.allocate` (`prepayment_id`, `allocation_date`, `allocations: [{document_id, amount}]`) to same-customer, same-currency issued invoices (realizing FX when rates differ). Reverse via `prepayment.allocation.reverse` (`allocation_id`, `reversal_date`, `reason`) and `prepayment.reverse` (`prepayment_id`, `reversal_date`, `reason`). See [README.md](README.md#customer-prepayment-deposits).

## Opening customer credits

Use `opening.context`, `opening.stage` and `opening.import` ([opening guide](opening-guide.md)). Use `credit.context` for same-customer, same-currency invoices and cash accounts. `credit.apply`, `credit.refund` and `settlement.reverse` apply, refund or reverse settlements.

## Bad debts and recoveries

Read `document.get` and `write_off.accounts`; use `write_off.submit`, `write_off.approve`, `write_off.reject` and `write_off.reverse` (independent reviewer required). See [README.md](README.md#bad-debt-journals).

## Commerce sales deliveries and returns

Read expected orders with `sales_order.list`, copied deliveries with `sales_delivery.list`, and held deliveries waiting for invoicing with `sales_delivery.page`. Retry a held delivery with `sales_delivery.invoice` (`sales_delivery_id`, optional `series_id`, `exchange_rate`, `rate_type`). Toggle automatic issuance in `setup.configure` (`auto_issue_delivery_invoices`). Read copied sales returns with `sales_return.list` and waiting returns with `sales_return.page`. Retry a held return with `sales_return.credit` (`sales_return_id`, optional `series_id`, `credited_document_id`, `exchange_rate`, `rate_type`); return credit notes remain drafts for review and issue.
