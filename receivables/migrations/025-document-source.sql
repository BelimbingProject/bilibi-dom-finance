-- A draft invoice may name the Commerce document it was filled from.
-- One source has one receivable. Existing drafts have no source.
ALTER TABLE finance_receivables_documents
  ADD COLUMN source_kind varchar(40),
  ADD COLUMN source_id bigint,
  ADD CONSTRAINT finance_receivables_documents_source CHECK (
    (source_kind IS NULL) = (source_id IS NULL)
    AND (source_kind IS NULL OR source_kind IN ('commerce/quotation', 'commerce/sales_order'))
    AND (source_id IS NULL OR source_id > 0)
  );
CREATE UNIQUE INDEX finance_receivables_documents_source_unique
  ON finance_receivables_documents (company_id, source_kind, source_id)
  WHERE source_kind IS NOT NULL AND status <> 'discarded';
