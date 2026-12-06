-- finance/ledger 020: staged opening balances.
--
-- A large opening trial balance (many rows, for example one per account and
-- analytical dimension value) is retained as immutable source batches of up
-- to 500 rows and submitted once, as a whole, through the same approval
-- journal as a small import. A batch is never edited: an identical retry is a
-- no-op and a discard is a separate append-only record that retires the source
-- reference. The combined source is kept on the opening record, whose size
-- limit now fits 20 full batches.
CREATE TABLE finance_ledger_opening_stages (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  source_reference varchar(100) NOT NULL CHECK (btrim(source_reference) <> ''),
  part integer NOT NULL CHECK (part BETWEEN 1 AND 20),
  conversion_date date NOT NULL,
  currency_code varchar(3) NOT NULL,
  replaces_journal_id bigint,
  source_csv text NOT NULL CHECK (octet_length(source_csv) <= 131072),
  row_count integer NOT NULL CHECK (row_count BETWEEN 1 AND 500),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, source_reference, part)
);
CREATE INDEX finance_ledger_opening_stages_tenant_company
  ON finance_ledger_opening_stages (tenant_id, company_id, id);
CREATE TRIGGER finance_ledger_opening_stages_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_opening_stages
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_opening_stages_no_truncate
  BEFORE TRUNCATE ON finance_ledger_opening_stages
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_opening_stage_discards (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  source_reference varchar(100) NOT NULL CHECK (btrim(source_reference) <> ''),
  reason text CHECK (reason IS NULL OR length(btrim(reason)) BETWEEN 1 AND 500),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, source_reference)
);
CREATE INDEX finance_ledger_opening_stage_discards_tenant_company
  ON finance_ledger_opening_stage_discards (tenant_id, company_id, id);
CREATE TRIGGER finance_ledger_opening_stage_discards_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_opening_stage_discards
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_opening_stage_discards_no_truncate
  BEFORE TRUNCATE ON finance_ledger_opening_stage_discards
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

-- The combined source of a staged opening: 20 batches of 128 KiB.
ALTER TABLE finance_ledger_opening_balances
  DROP CONSTRAINT finance_ledger_opening_balances_source_csv_check;
ALTER TABLE finance_ledger_opening_balances
  ADD CONSTRAINT finance_ledger_opening_balances_source_csv_check
  CHECK (octet_length(source_csv) <= 2621440);
