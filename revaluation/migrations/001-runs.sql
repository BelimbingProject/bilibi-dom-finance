-- Unrealized foreign-currency revaluation runs. A run and its lines are
-- inserted once and never changed. Settings name the gain and loss accounts
-- and may be replaced.

CREATE TABLE finance_revaluation_settings (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  gain_account_id bigint NOT NULL,
  loss_account_id bigint NOT NULL,
  updated_by_user_id bigint NOT NULL CHECK (updated_by_user_id > 0),
  updated_by_impersonator_id bigint,
  updated_at timestamp(6) NOT NULL,
  UNIQUE (tenant_id, company_id),
  UNIQUE (id, tenant_id, company_id),
  CHECK (gain_account_id <> loss_account_id),
  FOREIGN KEY (gain_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT,
  FOREIGN KEY (loss_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT
);

CREATE TABLE finance_revaluation_runs (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  valuation_date date NOT NULL,
  rate_type varchar(40) NOT NULL CHECK (btrim(rate_type) <> ''),
  auto_reverse boolean NOT NULL,
  reversal_date date,
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  minor_units smallint NOT NULL CHECK (minor_units BETWEEN 0 AND 4),
  through_entry_number bigint NOT NULL CHECK (through_entry_number >= 0),
  gain_account_id bigint NOT NULL,
  loss_account_id bigint NOT NULL,
  functional_gain numeric(20, 4) NOT NULL CHECK (functional_gain >= 0),
  functional_loss numeric(20, 4) NOT NULL CHECK (functional_loss >= 0),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CHECK (entry_number > 0),
  reversal_entry_id bigint,
  reversal_entry_number bigint,
  recorded_by_user_id bigint NOT NULL CHECK (recorded_by_user_id > 0),
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL,
  UNIQUE (company_id, valuation_date),
  UNIQUE (id, tenant_id, company_id),
  CHECK (gain_account_id <> loss_account_id),
  CHECK (functional_gain > 0 OR functional_loss > 0),
  CHECK (
    (auto_reverse AND reversal_date IS NOT NULL AND reversal_entry_id IS NOT NULL
      AND reversal_entry_number IS NOT NULL AND reversal_entry_number > 0)
    OR (NOT auto_reverse AND reversal_date IS NULL AND reversal_entry_id IS NULL
      AND reversal_entry_number IS NULL)
  ),
  FOREIGN KEY (gain_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT,
  FOREIGN KEY (loss_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT,
  FOREIGN KEY (entry_id, company_id)
    REFERENCES finance_ledger_entries (id, company_id) ON DELETE RESTRICT,
  FOREIGN KEY (reversal_entry_id, company_id)
    REFERENCES finance_ledger_entries (id, company_id) ON DELETE RESTRICT
);

CREATE TABLE finance_revaluation_run_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  run_id bigint NOT NULL,
  line_number integer NOT NULL CHECK (line_number > 0),
  source_kind varchar(20) NOT NULL CHECK (source_kind IN ('receivable', 'payable', 'bank')),
  source_id bigint NOT NULL CHECK (source_id > 0),
  source_label varchar(200) NOT NULL,
  account_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  foreign_amount numeric(20, 4) NOT NULL,
  carrying_amount numeric(20, 4) NOT NULL,
  closing_rate numeric(30, 12) NOT NULL CHECK (closing_rate > 0),
  rate_id bigint,
  already_booked numeric(20, 4) NOT NULL,
  gain_loss numeric(20, 4) NOT NULL CHECK (gain_loss <> 0),
  UNIQUE (run_id, line_number),
  UNIQUE (run_id, source_kind, source_id),
  FOREIGN KEY (run_id, tenant_id, company_id)
    REFERENCES finance_revaluation_runs (id, tenant_id, company_id) ON DELETE RESTRICT,
  FOREIGN KEY (account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX finance_revaluation_run_lines_company_id_index
  ON finance_revaluation_run_lines (company_id, source_kind, source_id);

CREATE FUNCTION finance_revaluation_refuse_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'a revaluation run is kept as it was recorded';
END $$;

CREATE TRIGGER finance_revaluation_runs_append_only
  BEFORE UPDATE OR DELETE ON finance_revaluation_runs
  FOR EACH ROW EXECUTE FUNCTION finance_revaluation_refuse_change();
CREATE TRIGGER finance_revaluation_run_lines_append_only
  BEFORE UPDATE OR DELETE ON finance_revaluation_run_lines
  FOR EACH ROW EXECUTE FUNCTION finance_revaluation_refuse_change();
CREATE TRIGGER finance_revaluation_runs_no_truncate
  BEFORE TRUNCATE ON finance_revaluation_runs
  FOR EACH STATEMENT EXECUTE FUNCTION finance_revaluation_refuse_change();
CREATE TRIGGER finance_revaluation_run_lines_no_truncate
  BEFORE TRUNCATE ON finance_revaluation_run_lines
  FOR EACH STATEMENT EXECUTE FUNCTION finance_revaluation_refuse_change();
