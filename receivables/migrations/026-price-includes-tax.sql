-- Whether a document line's unit_price includes its tax (ADR 48, ADR 51).
-- Existing lines are tax-exclusive; ADD COLUMN ... NOT NULL DEFAULT false
-- populates existing rows via PostgreSQL's catalog default without firing
-- the draft-only row trigger on issued documents.
ALTER TABLE finance_receivables_document_lines
  ADD COLUMN price_includes_tax boolean NOT NULL DEFAULT false;
