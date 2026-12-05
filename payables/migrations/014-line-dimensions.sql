-- finance/payables 014: analytical dimension tags on a document line.
--
-- Each expense line keeps the tags chosen when the bill or debit note was
-- recorded. Posting copies them onto that line and the ledger checks them
-- in the same write. Tax and payable-control lines stay untagged.
-- A line already stored has no tags. Kept rows refuse updates, so that
-- guard is lifted only while those rows receive an empty list.

ALTER TABLE finance_payables_document_lines
  ADD COLUMN dimensions jsonb;

CREATE FUNCTION finance_payables_default_line_dimensions() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.dimensions IS NULL THEN
    NEW.dimensions := '[]'::jsonb;
  END IF;
  IF jsonb_typeof(NEW.dimensions) <> 'array' THEN
    RAISE EXCEPTION 'line dimensions must be a list' USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER finance_payables_document_lines_dimensions
  BEFORE INSERT OR UPDATE ON finance_payables_document_lines
  FOR EACH ROW EXECUTE FUNCTION finance_payables_default_line_dimensions();

DO $$
BEGIN
  EXECUTE 'ALTER TABLE finance_payables_document_lines DISABLE TRIGGER finance_payables_document_lines_kept';
  UPDATE finance_payables_document_lines
    SET dimensions = '[]'::jsonb
    WHERE dimensions IS NULL;
  EXECUTE 'ALTER TABLE finance_payables_document_lines ENABLE TRIGGER finance_payables_document_lines_kept';
END
$$;

ALTER TABLE finance_payables_document_lines
  ALTER COLUMN dimensions SET NOT NULL;

ALTER TABLE finance_payables_document_lines
  ADD CONSTRAINT finance_payables_document_lines_dimensions_array
  CHECK (jsonb_typeof(dimensions) = 'array');
