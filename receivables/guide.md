# Receivables

All operations take `company_id`; identity and tenant come from the credential. Use `/api/v1` or MCP to search, describe and read. Before a write, dry-check, show the review, get approval, then commit exact ordered inputs. Never call a write directly.

Start with `invoicing.readiness` (optional `as_of`) to check all first-invoice prerequisites in one read (book, chart, open period, default accounts, invoice series, active customer, optional tax codes) with `href` and `operation` keys.

1. Through `finance.ledger`, open the book, create accounts and open a fiscal year. New books use controlled bookkeeping; closed/missing periods refuse posting.
2. `setup.configure` sets default receivable (asset), income, optional `customer_deposit_account_id` (liability), `cash_discount_account_id`, `realized_fx_gain_account_id`, `realized_fx_loss_account_id`, `auto_issue_delivery_invoices` (default false) and `create_default_series: true` (creates missing `INV`/`CN`/`REC` series atomically). Deposit accounts are refused as receivables control; omitted fields stay unchanged. `setup.get` returns null before setup; `setup.changes` reads history.
3. Create `invoice`, `credit_note` and `payment` series (unique code/prefix; prefix defaults to empty, width 1, active true) unless created via `create_default_series`. Only name/active may change; numbers start at 1 on issue/payment.
4. `tax_code.create` takes an exact percentage string (at most 4 decimals) and an active liability account. Code and rate are immutable; update name/account/active only.
5. `customer.create` takes terms, optional `cash_discount_term_id`, availability and one of `record_kind` (`company`/`person`) + `record_id`, `new_company`, or `new_person`. Core owns the code; Company duplicates show under `changes.target.creation` (`new_company.create_anyway: {candidate_ids, reason}`). `customer.update` changes terms, `cash_discount_term_id`/`clear_cash_discount_term` and availability. Issuing requires an active customer and Core party.
6. `draft.create` takes kind, series, customer and optional `currency_code`, `rate_type`, `exchange_rate`, dates, description, lines and `cash_discount_term_id`. Foreign currencies take `rate_type` (default `spot`) or positive `exchange_rate` override (book currency requires `1`). Credit notes require `credited_document_id` and refuse cash discount terms. Lines take description, positive quantity, nonnegative unit price (`<= 4` decimals), optional income account, tax code and `tariff_code` (at most 32 characters).
7. `draft.update` preserves kind. Omit `lines` to keep snapshots, pass an array to replace, or `[]` to clear. Optional line `dimensions` take one active value per dimension (checked at posting). Empty date/description clears it. `draft.discard` retains the record without posting.
8. `document.issue` posts functional accounting (resolving `rate_type` on issue date if no `exchange_rate` is saved, plus realized FX on credit notes) using frozen party facts and dated billing address. Requires lines and positive total; undated drafts use today (`changes.after.issue_date`). Issued documents are immutable; correct with a credit note.
9. `payment.record` takes series/customer/date, optional `currency_code` + (`rate_type`/`exchange_rate`), net cash `amount`, active asset deposit account (never receivables control) and nonempty same-currency `allocations` (`{document_id, amount}`, optional `apply_cash_discount`, `cash_discount_term_id`, `discount_amount`), clearing functional balances and realizing FX.
10. `payment.reverse` takes payment ID, reversal date on/after payment and reason; posts the mirror once without setup/ledger-view authority.

Setup/tax/draft writes need ledger view; issue/payment also need `entries.post` (issuing also needs Companies/People and Addresses view). Customer link needs Companies view; creating a new party or recording a new customer relationship also needs Edit customers (built-in Sales role). Series edits and draft discard need only their own permission; reads need receivables view. Archived companies are read-only. Missing source view appears in `retention_refresh` without blocking issue.

Previews write no business, audit or retention rows. Use separate plans for dependent steps, two issues on one series, or settlements on one invoice. Independent steps may share a plan. Failed identities may skip, never series numbers.

Decimals are strings; dates are ISO `YYYY-MM-DD`. Unknown/immutable fields, numeric decimals and null are refused. Series, tax codes and cash discount terms use `page_size` (1–100) and `after_code`; `payment.list` and `prepayment.list` page newest first with a `total` and `search` all records; other lists use exclusive `after` IDs. On `document.page`/`get`, `party_code`/`party_name` freeze at issue (`null` on drafts; read live names via `customer.list`). Dated `document.get` needs `as_of` with all three pins (`through_entry_number`, `through_opening_batch_id`, `through_settlement_number`) or none. `aging.get` and `control.tie_out` return complete pins with functional and transaction totals. Committed results return `record` and `path`.

## Early-payment cash discounts

Manage discount terms with `cash_discount.list`, `.create` (`code`, `name`, `discount_days`, decimal `rate` in `(0, 100)`, optional income/expense `account_id`) and `.update` (`name`, `account_id` or `clear_account: true`, `active`). Configure `cash_discount_account_id` in `setup.configure` when terms omit an account. On `payment.record`, `apply_cash_discount: true` or `cash_discount_term_id` applies an active term within `issue_date + discount_days`; `discount_amount` sets an explicit rebate within the term's half-up maximum (rounded in transaction currency). When `finance/einvoice` is mounted and the actor can issue e-invoices, `payment.record` stages Type `02` Credit Notes per discounted validated e-invoice allocation and `payment.reverse` stages Type `03` Debit Notes (`payment.get` carries `fiscal_credit_note`/`fiscal_debit_note`); review `changes.facts.fiscal_notes` / `changes.fiscal_notes` before commit. Follow discounted settlements with `cash_discount.settlements` or stage pending notes idempotently via `finance.einvoice.settlement_note.stage`.

## Customer prepayment deposits

Use `prepayment.record` (`customer_id`, `deposit_date`, `amount`, `deposit_account_id`, optional `currency_code`, `rate_type`/`exchange_rate`, `prepayment_account_id`, `reference`, `description`) to post cash before an invoice exists. Read open deposits with `prepayment.open_summary`, `.list` and `.get`. Allocate via `prepayment.allocate` (`prepayment_id`, `allocation_date`, `allocations: [{document_id, amount}]`) to same-customer, same-currency issued invoices (realizing FX). Reverse via `prepayment.allocation.reverse` (`allocation_id`, `reversal_date`, `reason`) and `prepayment.reverse` (`prepayment_id`, `reversal_date`, `reason`).

## Opening customer credits

Use `opening.context`, `opening.stage` and `opening.import` ([opening guide](opening-guide.md)). Use `credit.context` for same-customer, same-currency invoices and cash accounts. `credit.apply`, `credit.refund` and `settlement.reverse` apply, refund or reverse settlements.

## Bad debts and recoveries

Read `document.get` and `write_off.accounts`; use `write_off.submit`, `.approve`, `.reject` and `.reverse` (independent reviewer required).

## Commerce sales orders, deliveries and returns

Confirmed orders copy to `sales_order.list`. Draft a linked invoice from an order via `sales_order.invoice` (`sales_order_id` or `order_id`; optional `series_id`, `exchange_rate`, `rate_type`), before or alongside delivery (settling uninvoiced deliveries). Deliveries copy to `sales_delivery.list`/`page`; prepare or retry via `sales_delivery.invoice` (`sales_delivery_id` or `delivery_id`; `auto_issue_delivery_invoices` auto-issues). Actively invoiced orders and deliveries mutually exclude; both keep order and `quotation_id` links. `tax_code` may be `null` on 0% lines; taxed lines need an active code. Read returns via `sales_return.list`/`page` and draft credits via `sales_return.credit` (`sales_return_id`, optional `series_id`, `credited_document_id`, `exchange_rate`, `rate_type`).
