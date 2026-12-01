-- finance/ledger 018: company-scoped analytical dimensions, dimension values,
-- and account-range or account-kind requirement rules.
--
-- Analytical dimensions (such as cost_center, department, or project) are
-- company configuration. Dimension codes and value codes are permanent and
-- rows are never hard-deleted, only deactivated so historical postings keep
-- valid references. Dimension rules declare when an active dimension is
-- required, optional, or forbidden for postings on matching accounts (either
-- by account_kind matching finance_ledger_accounts.account_type or by an
-- inclusive account code range using byte/C order). Within a company and
-- dimension, each account_kind appears at most once and account code ranges
-- never overlap; priority breaks ties when both a kind rule and a code-range
-- rule match the same account.

CREATE TABLE finance_ledger_dimensions (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  code varchar(32) NOT NULL,
  name varchar(100) NOT NULL,
  description varchar(500),
  is_active boolean NOT NULL DEFAULT true,
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_dimensions_code
    CHECK (code ~ '^[a-z][a-z0-9_-]{0,31}$'),
  CONSTRAINT finance_ledger_dimensions_name
    CHECK (btrim(name) <> ''),
  CONSTRAINT finance_ledger_dimensions_description
    CHECK (description IS NULL OR btrim(description) <> '')
);
CREATE UNIQUE INDEX finance_ledger_dimensions_id_company_unique
  ON finance_ledger_dimensions (id, company_id);
CREATE UNIQUE INDEX finance_ledger_dimensions_company_code_unique
  ON finance_ledger_dimensions (company_id, code);
CREATE INDEX finance_ledger_dimensions_tenant_company_index
  ON finance_ledger_dimensions (tenant_id, company_id);

CREATE FUNCTION finance_ledger_stamp_dimension() RETURNS trigger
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
    RAISE EXCEPTION 'an analytical dimension keeps its company, code and creation metadata'
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.updated_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_dimensions_stamp
  BEFORE INSERT OR UPDATE ON finance_ledger_dimensions
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_stamp_dimension();
CREATE TRIGGER finance_ledger_dimensions_kept
  BEFORE DELETE ON finance_ledger_dimensions
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_dimensions_no_truncate
  BEFORE TRUNCATE ON finance_ledger_dimensions
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_dimension_values (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  dimension_id bigint NOT NULL,
  code varchar(50) NOT NULL,
  name varchar(150) NOT NULL,
  description varchar(500),
  is_active boolean NOT NULL DEFAULT true,
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_dimension_values_code
    CHECK (code ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,49}$'),
  CONSTRAINT finance_ledger_dimension_values_name
    CHECK (btrim(name) <> ''),
  CONSTRAINT finance_ledger_dimension_values_description
    CHECK (description IS NULL OR btrim(description) <> ''),
  CONSTRAINT finance_ledger_dimension_values_dimension_fkey
    FOREIGN KEY (dimension_id, company_id)
    REFERENCES finance_ledger_dimensions (id, company_id)
    ON DELETE RESTRICT
);
CREATE UNIQUE INDEX finance_ledger_dimension_values_id_company_unique
  ON finance_ledger_dimension_values (id, company_id);
CREATE UNIQUE INDEX finance_ledger_dimension_values_id_dim_company_unique
  ON finance_ledger_dimension_values (id, dimension_id, company_id);
CREATE UNIQUE INDEX finance_ledger_dimension_values_company_dim_code_unique
  ON finance_ledger_dimension_values (company_id, dimension_id, code);
CREATE UNIQUE INDEX finance_ledger_dimension_values_company_dim_lower_code_unique
  ON finance_ledger_dimension_values (company_id, dimension_id, lower(code));
CREATE INDEX finance_ledger_dimension_values_tenant_company_dim_index
  ON finance_ledger_dimension_values (tenant_id, company_id, dimension_id);

CREATE FUNCTION finance_ledger_stamp_dimension_value() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  dim finance_ledger_dimensions%ROWTYPE;
BEGIN
  IF TG_OP = 'INSERT' THEN
    SELECT * INTO dim FROM finance_ledger_dimensions
    WHERE id = NEW.dimension_id AND company_id = NEW.company_id;

    IF NOT FOUND OR dim.tenant_id <> NEW.tenant_id THEN
      RAISE EXCEPTION 'analytical dimension % does not belong to tenant % company %',
        NEW.dimension_id, NEW.tenant_id, NEW.company_id
        USING ERRCODE = 'restrict_violation';
    END IF;

    IF NOT dim.is_active THEN
      RAISE EXCEPTION 'analytical dimension % is inactive', NEW.dimension_id
        USING ERRCODE = 'restrict_violation';
    END IF;

    NEW.created_at := clock_timestamp();
    NEW.updated_at := NEW.created_at;
    RETURN NEW;
  END IF;

  IF NEW.tenant_id <> OLD.tenant_id
    OR NEW.company_id <> OLD.company_id
    OR NEW.dimension_id <> OLD.dimension_id
    OR NEW.code <> OLD.code
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id
    OR NEW.created_at <> OLD.created_at THEN
    RAISE EXCEPTION 'a dimension value keeps its company, dimension, code and creation metadata'
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.updated_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_dimension_values_stamp
  BEFORE INSERT OR UPDATE ON finance_ledger_dimension_values
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_stamp_dimension_value();
CREATE TRIGGER finance_ledger_dimension_values_kept
  BEFORE DELETE ON finance_ledger_dimension_values
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_dimension_values_no_truncate
  BEFORE TRUNCATE ON finance_ledger_dimension_values
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_dimension_rules (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  dimension_id bigint NOT NULL,
  account_kind varchar(16),
  account_code_from varchar(50),
  account_code_to varchar(50),
  requirement varchar(16) NOT NULL,
  priority integer NOT NULL DEFAULT 100,
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_dimension_rules_account_kind
    CHECK (account_kind IS NULL OR account_kind IN ('asset', 'liability', 'equity', 'income', 'expense')),
  CONSTRAINT finance_ledger_dimension_rules_code_from
    CHECK (account_code_from IS NULL OR btrim(account_code_from) <> ''),
  CONSTRAINT finance_ledger_dimension_rules_code_to
    CHECK (account_code_to IS NULL OR btrim(account_code_to) <> ''),
  CONSTRAINT finance_ledger_dimension_rules_target CHECK (
    (account_kind IS NOT NULL AND account_code_from IS NULL AND account_code_to IS NULL)
    OR (
      account_kind IS NULL
      AND account_code_from IS NOT NULL
      AND account_code_to IS NOT NULL
      AND account_code_from COLLATE "C" <= account_code_to COLLATE "C"
    )
  ),
  CONSTRAINT finance_ledger_dimension_rules_requirement
    CHECK (requirement IN ('required', 'optional', 'forbidden')),
  CONSTRAINT finance_ledger_dimension_rules_priority
    CHECK (priority BETWEEN 1 AND 10000),
  CONSTRAINT finance_ledger_dimension_rules_dimension_fkey
    FOREIGN KEY (dimension_id, company_id)
    REFERENCES finance_ledger_dimensions (id, company_id)
    ON DELETE RESTRICT
);
CREATE UNIQUE INDEX finance_ledger_dimension_rules_id_company_unique
  ON finance_ledger_dimension_rules (id, company_id);
CREATE UNIQUE INDEX finance_ledger_dimension_rules_kind_unique
  ON finance_ledger_dimension_rules (company_id, dimension_id, account_kind)
  WHERE account_kind IS NOT NULL;
CREATE INDEX finance_ledger_dimension_rules_tenant_company_dim_index
  ON finance_ledger_dimension_rules (tenant_id, company_id, dimension_id, priority DESC, id);

CREATE FUNCTION finance_ledger_check_dimension_rule() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  dim finance_ledger_dimensions%ROWTYPE;
BEGIN
  SELECT * INTO dim FROM finance_ledger_dimensions
  WHERE id = NEW.dimension_id AND company_id = NEW.company_id;

  IF NOT FOUND OR dim.tenant_id <> NEW.tenant_id THEN
    RAISE EXCEPTION 'analytical dimension % does not belong to tenant % company %',
      NEW.dimension_id, NEW.tenant_id, NEW.company_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF TG_OP = 'INSERT' THEN
    IF NOT dim.is_active THEN
      RAISE EXCEPTION 'analytical dimension % is inactive', NEW.dimension_id
        USING ERRCODE = 'restrict_violation';
    END IF;
    NEW.created_at := clock_timestamp();
    NEW.updated_at := NEW.created_at;
  ELSE
    IF NEW.tenant_id <> OLD.tenant_id
      OR NEW.company_id <> OLD.company_id
      OR NEW.dimension_id <> OLD.dimension_id
      OR NEW.created_by_user_id <> OLD.created_by_user_id
      OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id
      OR NEW.created_at <> OLD.created_at THEN
      RAISE EXCEPTION 'a dimension rule keeps its company, dimension and creation metadata'
        USING ERRCODE = 'restrict_violation';
    END IF;
    NEW.updated_at := clock_timestamp();
  END IF;

  IF NEW.account_code_from IS NOT NULL THEN
    IF EXISTS (
      SELECT 1 FROM finance_ledger_dimension_rules r
      WHERE r.company_id = NEW.company_id
        AND r.dimension_id = NEW.dimension_id
        AND r.account_code_from IS NOT NULL
        AND (TG_OP = 'INSERT' OR r.id <> NEW.id)
        AND r.account_code_from COLLATE "C" <= NEW.account_code_to COLLATE "C"
        AND NEW.account_code_from COLLATE "C" <= r.account_code_to COLLATE "C"
    ) THEN
      RAISE EXCEPTION 'dimension rule account code range %..% overlaps an existing rule for dimension %',
        NEW.account_code_from, NEW.account_code_to, NEW.dimension_id
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_dimension_rules_check
  BEFORE INSERT OR UPDATE ON finance_ledger_dimension_rules
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_check_dimension_rule();
CREATE TRIGGER finance_ledger_dimension_rules_no_truncate
  BEFORE TRUNCATE ON finance_ledger_dimension_rules
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();
