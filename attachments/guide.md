# Finance source documents

Keep source files (supplier invoices, receipts, remittances, contracts, vouchers) linked to the Finance records they support. `company_id` is optional: omitted, it uses your active work company.

## Operations

- **`finance.attachments.list`**: Give `source` (for example `finance/payables/document`, `finance/payables/payment`, `finance/payables/prepayment`, `finance/receivables/document`, `finance/ledger/journal`) and `document_id`. Returns standing attachment IDs, file names and capture timestamps under `finance.attachments.view` plus the source record's view capabilities.
- **`finance.attachments.attach`**: Store a file as a retained source document and link it to an existing Finance record. Give `source`, `document_id`, `file_name`, standard base64 `content` (at most 8 MiB decoded) and optional `content_type` (defaults to `application/octet-stream`). Requires `finance.attachments.create`, `finance.ledger.view` and the source record's view capabilities. Always use `plan` and `commit` (never a review card): `plan` checks permissions, the target record, file digest and statutory `retain_until` without storing bytes; `commit` stores the retained file and links it in one audited write. Final records still accept additional attachments.
- **`finance.attachments.remove`**: End a standing attachment on a non-final record with `attachment_id` and `reason` (1–500 characters). Requires `finance.attachments.delete`, `finance.attachments.view` and the source record's view capabilities. Retained bytes remain preserved.
- **`finance.attachments.set_retention`**: Lengthen the company's statutory retention `years` (1–100) with a `reason`. Only a longer period is accepted.

## Receipt-to-draft-bill capture

When drafting a new supplier bill from a receipt or invoice file, pass optional `attachments: [{file_name, content, content_type?}]` directly to `finance.payables.bill.create` (through `plan` and `commit`) to create the draft bill and link its source files atomically in one step.
