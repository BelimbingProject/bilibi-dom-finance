-- finance/receivables 018: analytical dimension tags on a document line.
--
-- A draft line keeps the tags the person or agent chose. Issuing posts those
-- tags on the income lines and the ledger checks them in that same write.
-- Replacing a draft deletes its lines, so these tags go with them.

ALTER TABLE finance_receivables_document_lines
  ADD COLUMN dimensions jsonb;

CREATE FUNCTION finance_receivables_default_line_dimensions() RETURNS trigger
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

CREATE TRIGGER finance_receivables_document_lines_dimensions
  BEFORE INSERT OR UPDATE ON finance_receivables_document_lines
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_default_line_dimensions();

ALTER TABLE finance_receivables_document_lines
  ALTER COLUMN dimensions SET NOT NULL;

ALTER TABLE finance_receivables_document_lines
  ADD CONSTRAINT finance_receivables_document_lines_dimensions_array
  CHECK (jsonb_typeof(dimensions) = 'array');
