# Bank reconciliation guide

Import bank statements, match statement lines to ledger entries, post bank charges or interest, and finalise reconciliations. All write operations follow plan-then-commit and require `company_id` when no working company is selected.

## Workflow

1. **Bank accounts:** Inspect accounts with `finance.reconciliation.bank_account.list` or `.get`. Create one with `bank_account.create` (asset ledger account, optional currency and `import_mapping`) or update counter accounts, match window, and `import_mapping` with `bank_account.update`.
2. **Import a statement (`finance.reconciliation.statement.import`):**
   - Pass **either** structured `rows` **or** an uploaded file (`file_name` + base64 `content`, at most 8 MiB decoded; write-only) — never both.
   - Supported file formats: **CSV** (parsed through the bank account's `import_mapping` or an explicit `import_mapping`), **OFX/QFX** (1.x SGML and 2.x XML), and text-based **PDF** (parsed through `import_mapping`; encrypted or scanned image PDFs are refused). Set `format` (`auto`, `csv`, `ofx`, `pdf`) or let `auto` detect from bytes and file name.
   - Each tabular row takes `date` (`YYYY-MM-DD`), `description`, optional `reference`, optional `running_balance`, and either signed `amount` (positive = deposit/money in, negative = withdrawal/money out) or `debit` (money out) / `credit` (money in). Zero-amount rows are skipped and counted.
   - Dry-run (`plan`) previews line counts, total debits, total credits, net amount, opening/closing balance, prior statement closing balance, duplicate warnings, and sample lines without storing any file bytes or database rows.
   - Duplicate detection refuses duplicate files (SHA-256), duplicate line fingerprints, and duplicate `(date, amount, reference)` entries within the batch or across prior statements on the same bank account.
   - Period overlap with an existing statement on the bank account is refused. When balances are present (running balance, explicit `opening_balance`/`closing_balance`, or OFX `LEDGERBAL`), closing balance must equal opening balance plus net lines, and opening balance must equal the prior statement's closing balance.
   - Uploaded files are staged privately with a 1-day expiry during commit preparation (idempotent by `request_key`) and promoted to statutory retention on `finance/attachments` only when the statement commits. Requires `finance.reconciliation.statements.import`, `finance.reconciliation.view`, `finance.ledger.view`, and (for uploaded files) `finance.attachments.create`. Set `save_mapping: true` with `import_mapping` to save the mapping on the bank account in the same commit (`bank-accounts.manage` is also required when replacing an existing different mapping).
3. **Add a single statement line (`finance.reconciliation.statement_line.create`):**
   - Use for single-line entry or edge-case additions onto an existing open **rows-mode** bank statement (`statement_id`, `line_date`, `description`, `amount` or `debit`/`credit`, optional `reference`, optional `running_balance`).
   - File-backed statements (CSV, OFX, and PDF imports) are immutable and refused (`"this statement came from a bank file; import a corrected file instead"`). `line_date` must fall within the statement's `start_date..=end_date` and on or after any opening conversion date. Refuses duplicates, statements covered by a finalised reconciliation, and balance-tracked statements that a later statement already chains from.
4. **Match and post:**
   - Call `finance.reconciliation.unmatched.list` to inspect unmatched statement lines, matching-currency ledger entries, opening items, `suggestions` (one entry inside the match window with the same reference and amount, or the same amount) and `group_suggestions` (the entries inside that window that sum to one line). A line with two such entries, or with more entries than the search looks through, has no suggestion.
   - Match equal net sides with `finance.reconciliation.match.create`, including one of those suggestions, or undo a standing unfinalised match with `match.unmatch` (find IDs via `match.list`).
   - Post unmatched bank fees or interest directly with `finance.reconciliation.statement_line.post` (`kind: "charge"` or `"interest"`, optional `exchange_rate`).
5. **Reconcile and finalise:**
   - Preview figures with `reconciliation.preview`, open with `reconciliation.open`, and finalise at zero difference with `reconciliation.finalise` (requires a reason when statement lines are not yet in the books, and an independent finaliser while duty separation is on). Abandon an open reconciliation with `reconciliation.abandon`.
