-- The product tariff (HS) code a bill line carries, copied from the product
-- where one exists or typed on the line, so an SST return can break its rows
-- down by tariff code. It is also kept on the document's tax lines, which are
-- grouped by tax code and tariff code; existing rows carry the empty code and
-- keep their figures.

ALTER TABLE finance_payables_document_lines
  ADD COLUMN tariff_code varchar(32) NOT NULL DEFAULT '';

ALTER TABLE finance_payables_document_tax_lines
  ADD COLUMN tariff_code varchar(32) NOT NULL DEFAULT '';

DROP INDEX finance_payables_document_tax_lines_document_tax_code_unique;

CREATE UNIQUE INDEX finance_payables_document_tax_lines_document_tax_code_unique
  ON finance_payables_document_tax_lines (document_id, tax_code_id, tariff_code);

-- A tax line now totals the lines of its tax code and tariff code.
CREATE OR REPLACE FUNCTION finance_payables_check_document() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  document record;
BEGIN
  IF TG_TABLE_NAME = 'finance_payables_documents' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.document_id;
  END IF;

  SELECT total_net, total_tax INTO document
  FROM finance_payables_documents WHERE id = checked_id;

  IF NOT EXISTS (
    SELECT 1 FROM finance_payables_document_lines WHERE document_id = checked_id
  ) THEN
    RAISE EXCEPTION 'payables document % has no lines', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF document.total_net <> (SELECT sum(amount) FROM finance_payables_document_lines
                            WHERE document_id = checked_id)
    OR document.total_tax <> (SELECT COALESCE(sum(tax_amount), 0)
                              FROM finance_payables_document_tax_lines
                              WHERE document_id = checked_id) THEN
    RAISE EXCEPTION 'payables document % totals differ from its lines', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_payables_document_tax_lines t
    WHERE t.document_id = checked_id
      AND t.taxable_amount <> (
        SELECT COALESCE(sum(l.amount), 0) FROM finance_payables_document_lines l
        WHERE l.document_id = checked_id AND l.tax_code_id = t.tax_code_id
          AND l.tariff_code = t.tariff_code)
  ) OR EXISTS (
    SELECT 1 FROM finance_payables_document_lines l
    WHERE l.document_id = checked_id AND l.tax_code_id IS NOT NULL
      AND NOT EXISTS (
        SELECT 1 FROM finance_payables_document_tax_lines t
        WHERE t.document_id = checked_id AND t.tax_code_id = l.tax_code_id
          AND t.tariff_code = l.tariff_code)
  ) THEN
    RAISE EXCEPTION 'payables document % tax lines differ from its lines', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;
