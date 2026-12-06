-- Customer prepayment deposits, multi-currency allocations to issued invoices,
-- and owned reversals for Receivables.

ALTER TABLE finance_receivables_setups
  ADD COLUMN customer_deposit_account_id bigint;

ALTER TABLE finance_receivables_setup_changes
  DROP CONSTRAINT finance_receivables_setup_changes_field,
  ADD CONSTRAINT finance_receivables_setup_changes_field
    CHECK (
      field IN (
        'receivable_account_id',
        'income_account_id',
        'cash_discount_account_id',
        'realized_fx_gain_account_id',
        'realized_fx_loss_account_id',
        'customer_deposit_account_id'
      )
    );

CREATE TABLE finance_receivables_prepayments (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  customer_id bigint NOT NULL,
  prepayment_number bigint NOT NULL CHECK (prepayment_number > 0),
  prepayment_reference varchar(64) NOT NULL CHECK (length(btrim(prepayment_reference)) > 0),
  deposit_date date NOT NULL,
  currency_code varchar(3) NOT NULL,
  currency_minor_units smallint NOT NULL DEFAULT 2,
  functional_currency_code varchar(3) NOT NULL,
  exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  rate_type varchar(32),
  amount numeric(20, 4) NOT NULL CHECK (amount > 0),
  functional_amount numeric(20, 4) NOT NULL CHECK (functional_amount > 0),
  deposit_account_id bigint NOT NULL,
  prepayment_account_id bigint NOT NULL,
  reference varchar(100),
  description varchar(500),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CHECK (ledger_entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, prepayment_number),
  UNIQUE (company_id, prepayment_reference),
  UNIQUE (id, company_id),
  UNIQUE (company_id, ledger_entry_id),
  FOREIGN KEY (customer_id, company_id) REFERENCES finance_receivables_customers(id, company_id),
  CHECK (
    currency_code ~ '^[A-Z]{3}$'
    AND functional_currency_code ~ '^[A-Z]{3}$'
    AND currency_minor_units BETWEEN 0 AND 4
    AND (rate_type IS NULL OR btrim(rate_type) <> '')
  ),
  CHECK (
    exchange_rate > 0
    AND (
      currency_code <> functional_currency_code
      OR (exchange_rate = 1 AND rate_type IS NULL AND functional_amount = amount)
    )
  ),
  CHECK (deposit_account_id <> prepayment_account_id)
);

CREATE INDEX finance_receivables_prepayments_company_customer
  ON finance_receivables_prepayments (tenant_id, company_id, customer_id, currency_code, deposit_date, id);

CREATE INDEX finance_receivables_prepayments_company_date
  ON finance_receivables_prepayments (tenant_id, company_id, deposit_date, id);

CREATE TRIGGER finance_receivables_prepayments_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_prepayments
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_prepayments_retain
  BEFORE TRUNCATE ON finance_receivables_prepayments
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE FUNCTION finance_receivables_guard_prepayment() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR NO KEY UPDATE;
  IF NEW.prepayment_number IS DISTINCT FROM COALESCE(
    (SELECT max(prepayment_number) FROM finance_receivables_prepayments
     WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id), 0) + 1 THEN
    RAISE EXCEPTION 'prepayment % is not the next number for company %',
      NEW.prepayment_number, NEW.company_id
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_receivables_prepayments_number
  BEFORE INSERT ON finance_receivables_prepayments
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_guard_prepayment();

CREATE TABLE finance_receivables_prepayment_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  prepayment_id bigint NOT NULL,
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CHECK (length(btrim(reason)) > 0),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CHECK (ledger_entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (prepayment_id),
  UNIQUE (company_id, ledger_entry_id),
  FOREIGN KEY (prepayment_id, company_id) REFERENCES finance_receivables_prepayments(id, company_id)
);

CREATE TRIGGER finance_receivables_prepayment_reversals_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_prepayment_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_prepayment_reversals_retain
  BEFORE TRUNCATE ON finance_receivables_prepayment_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TABLE finance_receivables_prepayment_allocations (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  prepayment_id bigint NOT NULL,
  allocation_number bigint NOT NULL CONSTRAINT fr_pa_num_ck CHECK (allocation_number > 0),
  allocation_date date NOT NULL,
  currency_code varchar(3) NOT NULL,
  currency_minor_units smallint NOT NULL DEFAULT 2,
  functional_currency_code varchar(3) NOT NULL,
  amount numeric(20, 4) NOT NULL CONSTRAINT fr_pa_amt_ck CHECK (amount > 0),
  functional_deposit_amount numeric(20, 4) NOT NULL CONSTRAINT fr_pa_fdep_ck CHECK (functional_deposit_amount > 0),
  functional_settled_amount numeric(20, 4) NOT NULL CONSTRAINT fr_pa_fset_ck CHECK (functional_settled_amount > 0),
  realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  reference varchar(100),
  description varchar(500),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CONSTRAINT fr_pa_enum_ck CHECK (ledger_entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, allocation_number),
  UNIQUE (id, company_id),
  UNIQUE (company_id, ledger_entry_id),
  FOREIGN KEY (prepayment_id, company_id) REFERENCES finance_receivables_prepayments(id, company_id),
  CONSTRAINT fr_pa_curr_ck CHECK (
    currency_code ~ '^[A-Z]{3}$'
    AND functional_currency_code ~ '^[A-Z]{3}$'
    AND currency_minor_units BETWEEN 0 AND 4
  ),
  CONSTRAINT fr_pa_fx_ck CHECK (functional_deposit_amount - functional_settled_amount = realized_fx_gain_loss),
  CONSTRAINT fr_pa_book_ck CHECK (
    currency_code <> functional_currency_code
    OR (
      functional_deposit_amount = amount
      AND functional_settled_amount = amount
      AND realized_fx_gain_loss = 0
    )
  )
);

CREATE INDEX finance_receivables_prepayment_allocations_prepayment
  ON finance_receivables_prepayment_allocations (tenant_id, company_id, prepayment_id, allocation_date, id);

CREATE TRIGGER finance_receivables_prepayment_allocations_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_prepayment_allocations
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_prepayment_allocations_retain
  BEFORE TRUNCATE ON finance_receivables_prepayment_allocations
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TABLE finance_receivables_prepayment_allocation_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  allocation_id bigint NOT NULL,
  line_number integer NOT NULL CONSTRAINT fr_pal_lnum_ck CHECK (line_number > 0),
  document_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL CONSTRAINT fr_pal_curr_ck CHECK (currency_code ~ '^[A-Z]{3}$'),
  deposit_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1 CONSTRAINT fr_pal_drate_ck CHECK (deposit_exchange_rate > 0),
  invoice_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1 CONSTRAINT fr_pal_irate_ck CHECK (invoice_exchange_rate > 0),
  amount numeric(20, 4) NOT NULL CONSTRAINT fr_pal_amt_ck CHECK (amount > 0),
  functional_deposit_amount numeric(20, 4) NOT NULL CONSTRAINT fr_pal_fdep_ck CHECK (functional_deposit_amount > 0),
  functional_settled_amount numeric(20, 4) NOT NULL CONSTRAINT fr_pal_fset_ck CHECK (functional_settled_amount > 0),
  realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  UNIQUE (allocation_id, document_id),
  UNIQUE (allocation_id, line_number),
  FOREIGN KEY (allocation_id, company_id) REFERENCES finance_receivables_prepayment_allocations(id, company_id),
  FOREIGN KEY (document_id, company_id) REFERENCES finance_receivables_documents(id, company_id),
  CONSTRAINT fr_pal_fx_ck CHECK (functional_deposit_amount - functional_settled_amount = realized_fx_gain_loss)
);

CREATE INDEX finance_receivables_prepayment_allocation_lines_document
  ON finance_receivables_prepayment_allocation_lines (tenant_id, company_id, document_id, allocation_id);

CREATE TRIGGER finance_receivables_prepayment_allocation_lines_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_prepayment_allocation_lines
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_prepayment_allocation_lines_retain
  BEFORE TRUNCATE ON finance_receivables_prepayment_allocation_lines
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TABLE finance_receivables_prepayment_allocation_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  allocation_id bigint NOT NULL,
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CONSTRAINT fr_par_reason_ck CHECK (length(btrim(reason)) > 0),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CONSTRAINT fr_par_enum_ck CHECK (ledger_entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (allocation_id),
  UNIQUE (company_id, ledger_entry_id),
  FOREIGN KEY (allocation_id, company_id) REFERENCES finance_receivables_prepayment_allocations(id, company_id)
);

CREATE TRIGGER finance_receivables_prepayment_allocation_reversals_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_prepayment_allocation_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_prepayment_allocation_reversals_retain
  BEFORE TRUNCATE ON finance_receivables_prepayment_allocation_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE FUNCTION finance_receivables_guard_prepayment_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  dep finance_receivables_prepayments%ROWTYPE;
BEGIN
  SELECT * INTO STRICT dep FROM finance_receivables_prepayments
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.prepayment_id;

  IF NEW.reversal_date < dep.deposit_date THEN
    RAISE EXCEPTION 'prepayment reversal % cannot precede deposit date', NEW.prepayment_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_receivables_prepayment_allocations a
    WHERE a.tenant_id = NEW.tenant_id AND a.company_id = NEW.company_id
      AND a.prepayment_id = NEW.prepayment_id
      AND NOT EXISTS (
        SELECT 1 FROM finance_receivables_prepayment_allocation_reversals r
        WHERE r.tenant_id = NEW.tenant_id AND r.company_id = NEW.company_id
          AND r.allocation_id = a.id
      )
  ) THEN
    RAISE EXCEPTION 'prepayment % has active allocations and cannot be reversed', NEW.prepayment_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_receivables_prepayment_reversals_guard
  BEFORE INSERT ON finance_receivables_prepayment_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_guard_prepayment_reversal();

CREATE FUNCTION finance_receivables_guard_prepayment_allocation_number() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR NO KEY UPDATE;
  IF NEW.allocation_number IS DISTINCT FROM COALESCE(
    (SELECT max(allocation_number) FROM finance_receivables_prepayment_allocations
     WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id), 0) + 1 THEN
    RAISE EXCEPTION 'prepayment allocation % is not the next number for company %',
      NEW.allocation_number, NEW.company_id
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_receivables_prepayment_allocations_number
  BEFORE INSERT ON finance_receivables_prepayment_allocations
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_guard_prepayment_allocation_number();

CREATE FUNCTION finance_receivables_guard_prepayment_allocation_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  alloc finance_receivables_prepayment_allocations%ROWTYPE;
BEGIN
  SELECT * INTO STRICT alloc FROM finance_receivables_prepayment_allocations
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.allocation_id;

  IF NEW.reversal_date < alloc.allocation_date THEN
    RAISE EXCEPTION 'prepayment allocation reversal % cannot precede allocation date', NEW.allocation_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_receivables_prepayment_allocation_reversals_guard
  BEFORE INSERT ON finance_receivables_prepayment_allocation_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_guard_prepayment_allocation_reversal();

CREATE FUNCTION finance_receivables_prepayment_residual(
  t bigint,
  c bigint,
  prepayment bigint,
  day date,
  posting bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT CASE
    WHEN EXISTS (
      SELECT 1 FROM finance_receivables_prepayment_reversals r
      WHERE r.tenant_id = t AND r.company_id = c AND r.prepayment_id = p.id
        AND r.reversal_date <= day AND r.ledger_entry_number <= posting
    ) THEN 0::numeric
    ELSE p.amount - COALESCE((
      SELECT sum(a.amount)
      FROM finance_receivables_prepayment_allocations a
      WHERE a.tenant_id = t AND a.company_id = c AND a.prepayment_id = p.id
        AND a.allocation_date <= day AND a.ledger_entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_receivables_prepayment_allocation_reversals r
          WHERE r.tenant_id = t AND r.company_id = c AND r.allocation_id = a.id
            AND r.reversal_date <= day AND r.ledger_entry_number <= posting
        )
    ), 0)
  END
  FROM finance_receivables_prepayments p
  WHERE p.tenant_id = t AND p.company_id = c AND p.id = prepayment
$$;

CREATE FUNCTION finance_receivables_prepayment_functional_residual(
  t bigint,
  c bigint,
  prepayment bigint,
  day date,
  posting bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT CASE
    WHEN EXISTS (
      SELECT 1 FROM finance_receivables_prepayment_reversals r
      WHERE r.tenant_id = t AND r.company_id = c AND r.prepayment_id = p.id
        AND r.reversal_date <= day AND r.ledger_entry_number <= posting
    ) THEN 0::numeric
    ELSE p.functional_amount - COALESCE((
      SELECT sum(a.functional_deposit_amount)
      FROM finance_receivables_prepayment_allocations a
      WHERE a.tenant_id = t AND a.company_id = c AND a.prepayment_id = p.id
        AND a.allocation_date <= day AND a.ledger_entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_receivables_prepayment_allocation_reversals r
          WHERE r.tenant_id = t AND r.company_id = c AND r.allocation_id = a.id
            AND r.reversal_date <= day AND r.ledger_entry_number <= posting
        )
    ), 0)
  END
  FROM finance_receivables_prepayments p
  WHERE p.tenant_id = t AND p.company_id = c AND p.id = prepayment
$$;

CREATE FUNCTION finance_receivables_prepayment_remaining(prepayment_id bigint)
RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT finance_receivables_prepayment_residual(
    p.tenant_id, p.company_id, p.id, 'infinity'::date, 9223372036854775807
  )
  FROM finance_receivables_prepayments p
  WHERE p.id = prepayment_id
$$;

CREATE FUNCTION finance_receivables_prepayment_functional_remaining(prepayment_id bigint)
RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT finance_receivables_prepayment_functional_residual(
    p.tenant_id, p.company_id, p.id, 'infinity'::date, 9223372036854775807
  )
  FROM finance_receivables_prepayments p
  WHERE p.id = prepayment_id
$$;

CREATE OR REPLACE FUNCTION finance_receivables_residual(
  t bigint,
  c bigint,
  document bigint,
  day date,
  posting bigint,
  settlement bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT d.total
    - COALESCE((
        SELECT sum(n.total)
        FROM finance_receivables_documents n
        WHERE n.tenant_id = t AND n.company_id = c AND n.credited_document_id = d.id
          AND n.status = 'issued' AND n.issue_date <= day AND n.ledger_entry_number <= posting
      ), 0)
    - COALESCE((
        SELECT sum(a.amount)
        FROM finance_receivables_allocations a
        JOIN finance_receivables_payments p
          ON p.id = a.payment_id AND p.tenant_id = t AND p.company_id = c
        WHERE a.tenant_id = t AND a.company_id = c AND a.document_id = d.id
          AND p.payment_date <= day AND p.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_payment_reversals x
            WHERE x.tenant_id = t AND x.company_id = c AND x.payment_id = p.id
              AND x.reversal_date <= day AND x.ledger_entry_number <= posting
          )
      ), 0)
    - COALESCE((
        SELECT sum(l.amount)
        FROM finance_receivables_prepayment_allocation_lines l
        JOIN finance_receivables_prepayment_allocations a
          ON a.id = l.allocation_id AND a.tenant_id = t AND a.company_id = c
        WHERE l.tenant_id = t AND l.company_id = c AND l.document_id = d.id
          AND a.allocation_date <= day AND a.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_prepayment_allocation_reversals x
            WHERE x.tenant_id = t AND x.company_id = c AND x.allocation_id = a.id
              AND x.reversal_date <= day AND x.ledger_entry_number <= posting
          )
      ), 0)
    - COALESCE((
        SELECT sum(w.amount)
        FROM finance_receivables_write_offs w
        WHERE w.tenant_id = t AND w.company_id = c AND w.document_id = d.id
          AND EXISTS (
            SELECT 1 FROM finance_receivables_write_off_events e
            WHERE e.tenant_id = t AND e.company_id = c AND e.write_off_id = w.id
              AND e.event = 'approved' AND e.effective_date <= day AND e.ledger_entry_number <= posting
          )
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_write_off_events e
            WHERE e.tenant_id = t AND e.company_id = c AND e.write_off_id = w.id
              AND e.event = 'reversed' AND e.effective_date <= day AND e.ledger_entry_number <= posting
          )
      ), 0)
    - COALESCE((
        SELECT sum(CASE WHEN e.kind = 'reverse' THEN -e.amount ELSE e.amount END)
        FROM finance_receivables_settlements e
        WHERE e.tenant_id = t AND e.company_id = c
          AND (e.credit_document_id = d.id OR e.target_document_id = d.id)
          AND e.effective_date <= day AND e.settlement_number <= settlement
          AND (e.entry_number IS NULL OR e.entry_number <= posting)
      ), 0)
  FROM finance_receivables_documents d
  WHERE d.tenant_id = t AND d.company_id = c AND d.id = document
$$;

CREATE OR REPLACE FUNCTION finance_receivables_functional_residual(
  t bigint,
  c bigint,
  document bigint,
  day date,
  posting bigint,
  settlement bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT d.functional_total
    - COALESCE((
        SELECT sum(n.functional_settled_amount)
        FROM finance_receivables_documents n
        WHERE n.tenant_id = t AND n.company_id = c AND n.credited_document_id = d.id
          AND n.status = 'issued' AND n.issue_date <= day AND n.ledger_entry_number <= posting
      ), 0)
    - COALESCE((
        SELECT sum(a.functional_settled_amount)
        FROM finance_receivables_allocations a
        JOIN finance_receivables_payments p
          ON p.id = a.payment_id AND p.tenant_id = t AND p.company_id = c
        WHERE a.tenant_id = t AND a.company_id = c AND a.document_id = d.id
          AND p.payment_date <= day AND p.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_payment_reversals x
            WHERE x.tenant_id = t AND x.company_id = c AND x.payment_id = p.id
              AND x.reversal_date <= day AND x.ledger_entry_number <= posting
          )
      ), 0)
    - COALESCE((
        SELECT sum(l.functional_settled_amount)
        FROM finance_receivables_prepayment_allocation_lines l
        JOIN finance_receivables_prepayment_allocations a
          ON a.id = l.allocation_id AND a.tenant_id = t AND a.company_id = c
        WHERE l.tenant_id = t AND l.company_id = c AND l.document_id = d.id
          AND a.allocation_date <= day AND a.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_prepayment_allocation_reversals x
            WHERE x.tenant_id = t AND x.company_id = c AND x.allocation_id = a.id
              AND x.reversal_date <= day AND x.ledger_entry_number <= posting
          )
      ), 0)
    - COALESCE((
        SELECT sum(COALESCE(e.functional_amount, w.functional_amount))
        FROM finance_receivables_write_offs w
        JOIN finance_receivables_write_off_events e
          ON e.tenant_id = t AND e.company_id = c AND e.write_off_id = w.id AND e.event = 'approved'
        WHERE w.tenant_id = t AND w.company_id = c AND w.document_id = d.id
          AND e.effective_date <= day AND e.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_write_off_events r
            WHERE r.tenant_id = t AND r.company_id = c AND r.write_off_id = w.id
              AND r.event = 'reversed' AND r.effective_date <= day AND r.ledger_entry_number <= posting
          )
      ), 0)
    - COALESCE((
        SELECT sum(
          CASE
            WHEN e.credit_document_id = d.id THEN
              CASE WHEN e.kind = 'reverse' THEN -e.functional_amount ELSE e.functional_amount END
            ELSE
              CASE WHEN e.kind = 'reverse'
                THEN -COALESCE(e.target_functional_amount, e.functional_amount)
                ELSE COALESCE(e.target_functional_amount, e.functional_amount)
              END
          END
        )
        FROM finance_receivables_settlements e
        WHERE e.tenant_id = t AND e.company_id = c
          AND (e.credit_document_id = d.id OR e.target_document_id = d.id)
          AND e.effective_date <= day AND e.settlement_number <= settlement
          AND (e.entry_number IS NULL OR e.entry_number <= posting)
      ), 0)
  FROM finance_receivables_documents d
  WHERE d.tenant_id = t AND d.company_id = c AND d.id = document
$$;

CREATE FUNCTION finance_receivables_check_prepayment_allocation() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  alloc finance_receivables_prepayment_allocations%ROWTYPE;
  dep finance_receivables_prepayments%ROWTYPE;
  sum_amount numeric;
  sum_func_dep numeric;
  sum_func_settled numeric;
  sum_fx numeric;
  line_count integer;
BEGIN
  IF TG_TABLE_NAME = 'finance_receivables_prepayment_allocations' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.allocation_id;
  END IF;

  SELECT * INTO STRICT alloc FROM finance_receivables_prepayment_allocations WHERE id = checked_id;
  SELECT * INTO STRICT dep FROM finance_receivables_prepayments WHERE id = alloc.prepayment_id;

  IF EXISTS (
    SELECT 1 FROM finance_receivables_prepayment_reversals r
    WHERE r.tenant_id = alloc.tenant_id AND r.company_id = alloc.company_id
      AND r.prepayment_id = dep.id
  ) THEN
    RAISE EXCEPTION 'prepayment % is reversed and cannot be allocated', dep.id
      USING ERRCODE = 'check_violation';
  END IF;

  IF alloc.allocation_date < dep.deposit_date THEN
    RAISE EXCEPTION 'prepayment allocation % cannot precede deposit date', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF alloc.currency_code <> dep.currency_code
    OR alloc.functional_currency_code <> dep.functional_currency_code THEN
    RAISE EXCEPTION 'prepayment allocation % must match the deposit currency', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  SELECT count(*)::integer,
         COALESCE(sum(amount), 0),
         COALESCE(sum(functional_deposit_amount), 0),
         COALESCE(sum(functional_settled_amount), 0),
         COALESCE(sum(realized_fx_gain_loss), 0)
  INTO line_count, sum_amount, sum_func_dep, sum_func_settled, sum_fx
  FROM finance_receivables_prepayment_allocation_lines
  WHERE allocation_id = checked_id;

  IF line_count = 0
    OR sum_amount <> alloc.amount
    OR sum_func_dep <> alloc.functional_deposit_amount
    OR sum_func_settled <> alloc.functional_settled_amount
    OR sum_fx <> alloc.realized_fx_gain_loss THEN
    RAISE EXCEPTION 'prepayment allocation % lines do not equal its totals', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF finance_receivables_prepayment_remaining(dep.id) < 0
    OR finance_receivables_prepayment_functional_remaining(dep.id) < 0 THEN
    RAISE EXCEPTION 'prepayment allocation % exceeds the deposit remaining balance', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_receivables_prepayment_allocation_lines l
    JOIN finance_receivables_documents d ON d.id = l.document_id
    WHERE l.allocation_id = checked_id
      AND (
        d.kind <> 'invoice'
        OR d.status <> 'issued'
        OR d.customer_id <> dep.customer_id
        OR d.currency_code <> dep.currency_code
        OR d.functional_currency_code <> dep.functional_currency_code
        OR l.currency_code <> dep.currency_code
        OR d.issue_date > alloc.allocation_date
        OR finance_receivables_outstanding(d.id) < 0
        OR finance_receivables_functional_outstanding(d.id) < 0
      )
  ) THEN
    RAISE EXCEPTION 'prepayment allocation % settles an invalid or over-allocated invoice', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER fr_prepayment_allocations_guard
  AFTER INSERT ON finance_receivables_prepayment_allocations
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_check_prepayment_allocation();

CREATE CONSTRAINT TRIGGER fr_prepayment_allocation_lines_guard
  AFTER INSERT ON finance_receivables_prepayment_allocation_lines
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_check_prepayment_allocation();
