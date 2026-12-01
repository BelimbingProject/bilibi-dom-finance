-- finance/ledger 016: company-scoped exchange rate types and append-only dated
-- exchange rates for multi-currency bookkeeping.
--
-- Rate types are company configuration (for example spot or closing); a code
-- is permanent and rows are never deleted, only renamed, described or
-- deactivated. Exchange rates are strictly append-only: each (company, rate
-- type, from_currency, to_currency, effective_date) slot starts with one
-- initial row (supersedes_rate_id IS NULL), and any correction appends a new
-- row pointing at the immediately preceding row with a mandatory reason. The
-- two partial unique indexes guarantee one linear chain per slot so historical
-- effective-date lookups are reproducible for audits.

CREATE TABLE finance_ledger_exchange_rate_types (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  code varchar(32) NOT NULL,
  name varchar(100) NOT NULL,
  description varchar(500),
  active boolean NOT NULL DEFAULT true,
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_exchange_rate_types_code
    CHECK (code ~ '^[a-z][a-z0-9_-]{0,31}$'),
  CONSTRAINT finance_ledger_exchange_rate_types_name
    CHECK (btrim(name) <> ''),
  CONSTRAINT finance_ledger_exchange_rate_types_description
    CHECK (description IS NULL OR btrim(description) <> '')
);
CREATE UNIQUE INDEX finance_ledger_exchange_rate_types_id_company_unique
  ON finance_ledger_exchange_rate_types (id, company_id);
CREATE UNIQUE INDEX finance_ledger_exchange_rate_types_company_code_unique
  ON finance_ledger_exchange_rate_types (company_id, code);
CREATE INDEX finance_ledger_exchange_rate_types_tenant_company_index
  ON finance_ledger_exchange_rate_types (tenant_id, company_id);

CREATE FUNCTION finance_ledger_stamp_exchange_rate_type() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'INSERT' THEN
    NEW.created_at := clock_timestamp();
    NEW.updated_at := NEW.created_at;
    RETURN NEW;
  END IF;

  IF NEW.tenant_id <> OLD.tenant_id
    OR NEW.company_id <> OLD.company_id
    OR NEW.code <> OLD.code
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id
    OR NEW.created_at <> OLD.created_at THEN
    RAISE EXCEPTION 'an exchange rate type keeps its company, code and creation metadata'
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.updated_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_exchange_rate_types_stamp
  BEFORE INSERT OR UPDATE ON finance_ledger_exchange_rate_types
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_stamp_exchange_rate_type();
CREATE TRIGGER finance_ledger_exchange_rate_types_kept
  BEFORE DELETE ON finance_ledger_exchange_rate_types
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_exchange_rate_types_no_truncate
  BEFORE TRUNCATE ON finance_ledger_exchange_rate_types
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_exchange_rates (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  rate_type_id bigint NOT NULL,
  from_currency varchar(3) NOT NULL,
  to_currency varchar(3) NOT NULL,
  effective_date date NOT NULL,
  rate numeric(30, 12) NOT NULL,
  source varchar(200),
  note varchar(500),
  supersedes_rate_id bigint,
  supersede_reason varchar(500),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_exchange_rates_from_currency
    CHECK (from_currency ~ '^[A-Z]{3}$'),
  CONSTRAINT finance_ledger_exchange_rates_to_currency
    CHECK (to_currency ~ '^[A-Z]{3}$'),
  CONSTRAINT finance_ledger_exchange_rates_distinct_currencies
    CHECK (from_currency <> to_currency),
  CONSTRAINT finance_ledger_exchange_rates_positive_rate
    CHECK (rate > 0),
  CONSTRAINT finance_ledger_exchange_rates_source
    CHECK (source IS NULL OR btrim(source) <> ''),
  CONSTRAINT finance_ledger_exchange_rates_note
    CHECK (note IS NULL OR btrim(note) <> ''),
  CONSTRAINT finance_ledger_exchange_rates_supersedes_self
    CHECK (supersedes_rate_id IS NULL OR supersedes_rate_id <> id),
  CONSTRAINT finance_ledger_exchange_rates_supersede_reason CHECK (
    (supersedes_rate_id IS NULL AND supersede_reason IS NULL)
    OR (supersedes_rate_id IS NOT NULL AND supersede_reason IS NOT NULL AND btrim(supersede_reason) <> '')
  ),
  CONSTRAINT finance_ledger_exchange_rates_rate_type_fkey
    FOREIGN KEY (rate_type_id, company_id)
    REFERENCES finance_ledger_exchange_rate_types (id, company_id)
    ON DELETE RESTRICT
);
CREATE UNIQUE INDEX finance_ledger_exchange_rates_id_company_unique
  ON finance_ledger_exchange_rates (id, company_id);
ALTER TABLE finance_ledger_exchange_rates
  ADD CONSTRAINT finance_ledger_exchange_rates_supersedes_fkey
  FOREIGN KEY (supersedes_rate_id, company_id)
  REFERENCES finance_ledger_exchange_rates (id, company_id)
  ON DELETE RESTRICT;
CREATE UNIQUE INDEX finance_ledger_exchange_rates_first_unique
  ON finance_ledger_exchange_rates (company_id, rate_type_id, from_currency, to_currency, effective_date)
  WHERE supersedes_rate_id IS NULL;
CREATE UNIQUE INDEX finance_ledger_exchange_rates_supersedes_unique
  ON finance_ledger_exchange_rates (company_id, supersedes_rate_id)
  WHERE supersedes_rate_id IS NOT NULL;
CREATE INDEX finance_ledger_exchange_rates_lookup_index
  ON finance_ledger_exchange_rates (tenant_id, company_id, rate_type_id, from_currency, to_currency, effective_date DESC, id DESC);
CREATE INDEX finance_ledger_exchange_rates_company_date_index
  ON finance_ledger_exchange_rates (tenant_id, company_id, effective_date DESC, id DESC);

CREATE FUNCTION finance_ledger_record_exchange_rate() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  rt finance_ledger_exchange_rate_types%ROWTYPE;
  prev finance_ledger_exchange_rates%ROWTYPE;
BEGIN
  SELECT * INTO rt FROM finance_ledger_exchange_rate_types
  WHERE id = NEW.rate_type_id AND company_id = NEW.company_id;

  IF NOT FOUND OR rt.tenant_id <> NEW.tenant_id THEN
    RAISE EXCEPTION 'exchange rate type % does not belong to tenant % company %',
      NEW.rate_type_id, NEW.tenant_id, NEW.company_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.supersedes_rate_id IS NULL THEN
    IF NOT rt.active THEN
      RAISE EXCEPTION 'exchange rate type % is inactive', NEW.rate_type_id
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSE
    SELECT * INTO prev FROM finance_ledger_exchange_rates
    WHERE id = NEW.supersedes_rate_id AND company_id = NEW.company_id;

    IF NOT FOUND
      OR prev.tenant_id <> NEW.tenant_id
      OR prev.rate_type_id <> NEW.rate_type_id
      OR prev.from_currency <> NEW.from_currency
      OR prev.to_currency <> NEW.to_currency
      OR prev.effective_date <> NEW.effective_date THEN
      RAISE EXCEPTION 'an exchange rate can only supersede a rate for the same company, rate type, currencies and effective date'
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  NEW.recorded_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_exchange_rates_record
  BEFORE INSERT ON finance_ledger_exchange_rates
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_record_exchange_rate();
CREATE TRIGGER finance_ledger_exchange_rates_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_exchange_rates
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_exchange_rates_no_truncate
  BEFORE TRUNCATE ON finance_ledger_exchange_rates
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();
