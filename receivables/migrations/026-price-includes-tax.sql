-- Whether a document line's unit_price includes its tax (ADR 48, ADR 51).
-- Existing lines are tax-exclusive.
ALTER TABLE finance_receivables_document_lines
  ADD COLUMN price_includes_tax boolean;

UPDATE finance_receivables_document_lines
  SET price_includes_tax = false
  WHERE price_includes_tax IS NULL;

ALTER TABLE finance_receivables_document_lines
  ALTER COLUMN price_includes_tax SET DEFAULT false,
  ALTER COLUMN price_includes_tax SET NOT NULL;
