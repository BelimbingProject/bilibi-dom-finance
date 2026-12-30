-- The acknowledgement the filer got back after filing a finalised return.
-- Each finalised version is its own return row, so a record names the exact
-- version filed. Append-only like every other SST table: a correction is a new
-- record and the earlier ones stay as proof. The database numbers each
-- company's records, stamps their times and refuses one on a return that is
-- not finalised.

CREATE TABLE finance_sst_return_filings (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  filing_number bigint NOT NULL,
  return_id bigint NOT NULL,
  filed_as varchar(16) NOT NULL,
  filed_on date NOT NULL,
  acknowledgement varchar(100) NOT NULL,
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL,
  CONSTRAINT finance_sst_return_filings_return_fkey
    FOREIGN KEY (return_id, company_id)
    REFERENCES finance_sst_returns (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_sst_return_filings_filing_number CHECK (filing_number > 0),
  CONSTRAINT finance_sst_return_filings_filed_as
    CHECK (filed_as IN ('original', 'amendment')),
  CONSTRAINT finance_sst_return_filings_acknowledgement
    CHECK (btrim(acknowledgement) <> '')
);

CREATE UNIQUE INDEX finance_sst_return_filings_company_number_unique
  ON finance_sst_return_filings (company_id, filing_number);

CREATE INDEX finance_sst_return_filings_return_index
  ON finance_sst_return_filings (company_id, return_id);

CREATE FUNCTION finance_sst_record_filing() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM finance_sst_return_events
    WHERE return_id = NEW.return_id AND action = 'finalised'
  ) THEN
    RAISE EXCEPTION 'return % is not finalised: it has no filing to record', NEW.return_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.filing_number := COALESCE(
    (SELECT max(filing_number) FROM finance_sst_return_filings
     WHERE company_id = NEW.company_id), 0) + 1;
  NEW.recorded_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_sst_return_filings_record BEFORE INSERT ON finance_sst_return_filings
  FOR EACH ROW EXECUTE FUNCTION finance_sst_record_filing();

CREATE TRIGGER finance_sst_return_filings_append_only BEFORE UPDATE OR DELETE ON finance_sst_return_filings
  FOR EACH ROW EXECUTE FUNCTION finance_sst_refuse_change();

CREATE TRIGGER finance_sst_return_filings_no_truncate BEFORE TRUNCATE ON finance_sst_return_filings
  FOR EACH STATEMENT EXECUTE FUNCTION finance_sst_refuse_change();
