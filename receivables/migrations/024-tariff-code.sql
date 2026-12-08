-- The product tariff (HS) code a document line carries, copied from the
-- product where one exists or typed on the line, so an SST return can break
-- its rows down by tariff code. It is also kept on the document's tax lines,
-- which are grouped by tax code and tariff code; existing rows carry the empty
-- code and keep their figures.

ALTER TABLE finance_receivables_document_lines
  ADD COLUMN tariff_code varchar(32) NOT NULL DEFAULT '';

ALTER TABLE finance_receivables_document_tax_lines
  ADD COLUMN tariff_code varchar(32) NOT NULL DEFAULT '';

DROP INDEX finance_receivables_document_tax_lines_document_tax_code_unique;

CREATE UNIQUE INDEX finance_receivables_document_tax_lines_document_tax_code_unique
  ON finance_receivables_document_tax_lines (document_id, tax_code_id, tariff_code);
