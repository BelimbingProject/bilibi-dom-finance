-- Supplier prepayment advances, multi-currency allocations to posted bills,
-- and owned reversals for Payables.

ALTER TABLE finance_payables_settings
  ADD COLUMN supplier_advance_account_id bigint;

ALTER TABLE finance_payables_settings_changes
  ADD COLUMN old_supplier_advance_account_id bigint,
  ADD COLUMN new_supplier_advance_account_id bigint;

CREATE TABLE finance_payables_prepayments (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  vendor_id bigint NOT NULL,
  party_key varchar(200) NOT NULL CHECK (length(btrim(party_key)) > 0),
  party_code varchar(100) NOT NULL CHECK (length(btrim(party_code)) > 0),
  party_name varchar(200) NOT NULL CHECK (length(btrim(party_name)) > 0),
  prepayment_number bigint NOT NULL CHECK (prepayment_number > 0),
  prepayment_reference varchar(64) NOT NULL CHECK (length(btrim(prepayment_reference)) > 0),
  payment_date date NOT NULL,
  currency_code varchar(3) NOT NULL,
  currency_minor_units smallint NOT NULL DEFAULT 2,
  book_currency_code varchar(3) NOT NULL,
  exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  amount numeric(20, 4) NOT NULL CHECK (amount > 0),
  functional_amount numeric(20, 4) NOT NULL CHECK (functional_amount > 0),
  paid_from_account_id bigint NOT NULL,
  prepayment_account_id bigint NOT NULL,
  reference varchar(100),
  description varchar(500),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CHECK (entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, prepayment_number),
  UNIQUE (company_id, prepayment_reference),
  UNIQUE (id, company_id),
  UNIQUE (company_id, entry_id),
  FOREIGN KEY (tenant_id, company_id, vendor_id) REFERENCES finance_payables_vendors(tenant_id, company_id, id),
  CHECK (
    currency_code ~ '^[A-Z]{3}$'
    AND book_currency_code ~ '^[A-Z]{3}$'
    AND currency_minor_units BETWEEN 0 AND 4
  ),
  CHECK (
    exchange_rate > 0
    AND (
      currency_code <> book_currency_code
      OR (exchange_rate = 1 AND functional_amount = amount)
    )
  ),
  CHECK (paid_from_account_id <> prepayment_account_id)
);

CREATE INDEX finance_payables_prepayments_company_vendor
  ON finance_payables_prepayments (tenant_id, company_id, vendor_id, currency_code, payment_date, id);

CREATE INDEX finance_payables_prepayments_company_date
  ON finance_payables_prepayments (tenant_id, company_id, payment_date, id);

CREATE TRIGGER finance_payables_prepayments_kept
  BEFORE UPDATE OR DELETE ON finance_payables_prepayments
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_prepayments_retain
  BEFORE TRUNCATE ON finance_payables_prepayments
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE FUNCTION finance_payables_guard_prepayment() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR NO KEY UPDATE;
  IF NEW.prepayment_number IS DISTINCT FROM COALESCE(
    (SELECT max(prepayment_number) FROM finance_payables_prepayments
     WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id), 0) + 1 THEN
    RAISE EXCEPTION 'supplier advance % is not the next number for company %',
      NEW.prepayment_number, NEW.company_id
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_prepayments_number
  BEFORE INSERT ON finance_payables_prepayments
  FOR EACH ROW EXECUTE FUNCTION finance_payables_guard_prepayment();

CREATE TABLE finance_payables_prepayment_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  prepayment_id bigint NOT NULL,
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CHECK (length(btrim(reason)) > 0),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CHECK (entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (prepayment_id),
  UNIQUE (company_id, entry_id),
  FOREIGN KEY (prepayment_id, company_id) REFERENCES finance_payables_prepayments(id, company_id)
);

CREATE TRIGGER finance_payables_prepayment_reversals_kept
  BEFORE UPDATE OR DELETE ON finance_payables_prepayment_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_prepayment_reversals_retain
  BEFORE TRUNCATE ON finance_payables_prepayment_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TABLE finance_payables_prepayment_allocations (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  prepayment_id bigint NOT NULL,
  allocation_number bigint NOT NULL CONSTRAINT fp_pa_num_ck CHECK (allocation_number > 0),
  allocation_date date NOT NULL,
  currency_code varchar(3) NOT NULL,
  currency_minor_units smallint NOT NULL DEFAULT 2,
  book_currency_code varchar(3) NOT NULL,
  amount numeric(20, 4) NOT NULL CONSTRAINT fp_pa_amt_ck CHECK (amount > 0),
  functional_advance_amount numeric(20, 4) NOT NULL CONSTRAINT fp_pa_fadv_ck CHECK (functional_advance_amount > 0),
  functional_settled_amount numeric(20, 4) NOT NULL CONSTRAINT fp_pa_fset_ck CHECK (functional_settled_amount > 0),
  realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  reference varchar(100),
  description varchar(500),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CONSTRAINT fp_pa_enum_ck CHECK (entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, allocation_number),
  UNIQUE (id, company_id),
  UNIQUE (company_id, entry_id),
  FOREIGN KEY (prepayment_id, company_id) REFERENCES finance_payables_prepayments(id, company_id),
  CONSTRAINT fp_pa_curr_ck CHECK (
    currency_code ~ '^[A-Z]{3}$'
    AND book_currency_code ~ '^[A-Z]{3}$'
    AND currency_minor_units BETWEEN 0 AND 4
  ),
  CONSTRAINT fp_pa_fx_ck CHECK (functional_settled_amount - functional_advance_amount = realized_fx_gain_loss),
  CONSTRAINT fp_pa_book_ck CHECK (
    currency_code <> book_currency_code
    OR (
      functional_advance_amount = amount
      AND functional_settled_amount = amount
      AND realized_fx_gain_loss = 0
    )
  )
);

CREATE INDEX finance_payables_prepayment_allocations_prepayment
  ON finance_payables_prepayment_allocations (tenant_id, company_id, prepayment_id, allocation_date, id);

CREATE TRIGGER finance_payables_prepayment_allocations_kept
  BEFORE UPDATE OR DELETE ON finance_payables_prepayment_allocations
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_prepayment_allocations_retain
  BEFORE TRUNCATE ON finance_payables_prepayment_allocations
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TABLE finance_payables_prepayment_allocation_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  allocation_id bigint NOT NULL,
  line_number integer NOT NULL CONSTRAINT fp_pal_lnum_ck CHECK (line_number > 0),
  document_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL CONSTRAINT fp_pal_curr_ck CHECK (currency_code ~ '^[A-Z]{3}$'),
  advance_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1 CONSTRAINT fp_pal_arate_ck CHECK (advance_exchange_rate > 0),
  bill_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1 CONSTRAINT fp_pal_brate_ck CHECK (bill_exchange_rate > 0),
  amount numeric(20, 4) NOT NULL CONSTRAINT fp_pal_amt_ck CHECK (amount > 0),
  functional_advance_amount numeric(20, 4) NOT NULL CONSTRAINT fp_pal_fadv_ck CHECK (functional_advance_amount > 0),
  functional_settled_amount numeric(20, 4) NOT NULL CONSTRAINT fp_pal_fset_ck CHECK (functional_settled_amount > 0),
  realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  UNIQUE (allocation_id, document_id),
  UNIQUE (allocation_id, line_number),
  FOREIGN KEY (allocation_id, company_id) REFERENCES finance_payables_prepayment_allocations(id, company_id),
  FOREIGN KEY (document_id, company_id) REFERENCES finance_payables_documents(id, company_id),
  CONSTRAINT fp_pal_fx_ck CHECK (functional_settled_amount - functional_advance_amount = realized_fx_gain_loss)
);

CREATE INDEX finance_payables_prepayment_allocation_lines_document
  ON finance_payables_prepayment_allocation_lines (tenant_id, company_id, document_id, allocation_id);

CREATE TRIGGER finance_payables_prepayment_allocation_lines_kept
  BEFORE UPDATE OR DELETE ON finance_payables_prepayment_allocation_lines
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_prepayment_allocation_lines_retain
  BEFORE TRUNCATE ON finance_payables_prepayment_allocation_lines
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TABLE finance_payables_prepayment_allocation_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  allocation_id bigint NOT NULL,
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CONSTRAINT fp_par_reason_ck CHECK (length(btrim(reason)) > 0),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CONSTRAINT fp_par_enum_ck CHECK (entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (allocation_id),
  UNIQUE (company_id, entry_id),
  FOREIGN KEY (allocation_id, company_id) REFERENCES finance_payables_prepayment_allocations(id, company_id)
);

CREATE TRIGGER finance_payables_prepayment_allocation_reversals_kept
  BEFORE UPDATE OR DELETE ON finance_payables_prepayment_allocation_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_prepayment_allocation_reversals_retain
  BEFORE TRUNCATE ON finance_payables_prepayment_allocation_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE FUNCTION finance_payables_guard_prepayment_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  adv finance_payables_prepayments%ROWTYPE;
BEGIN
  SELECT * INTO STRICT adv FROM finance_payables_prepayments
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.prepayment_id;

  IF NEW.reversal_date < adv.payment_date THEN
    RAISE EXCEPTION 'supplier advance reversal % cannot precede payment date', NEW.prepayment_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_payables_prepayment_allocations a
    WHERE a.tenant_id = NEW.tenant_id AND a.company_id = NEW.company_id
      AND a.prepayment_id = NEW.prepayment_id
      AND NOT EXISTS (
        SELECT 1 FROM finance_payables_prepayment_allocation_reversals r
        WHERE r.tenant_id = NEW.tenant_id AND r.company_id = NEW.company_id
          AND r.allocation_id = a.id
      )
  ) THEN
    RAISE EXCEPTION 'supplier advance % has active allocations and cannot be reversed', NEW.prepayment_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_prepayment_reversals_guard
  BEFORE INSERT ON finance_payables_prepayment_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_payables_guard_prepayment_reversal();

CREATE FUNCTION finance_payables_guard_prepayment_allocation_number() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR NO KEY UPDATE;
  IF NEW.allocation_number IS DISTINCT FROM COALESCE(
    (SELECT max(allocation_number) FROM finance_payables_prepayment_allocations
     WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id), 0) + 1 THEN
    RAISE EXCEPTION 'supplier advance allocation % is not the next number for company %',
      NEW.allocation_number, NEW.company_id
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_prepayment_allocations_number
  BEFORE INSERT ON finance_payables_prepayment_allocations
  FOR EACH ROW EXECUTE FUNCTION finance_payables_guard_prepayment_allocation_number();

CREATE FUNCTION finance_payables_guard_prepayment_allocation_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  alloc finance_payables_prepayment_allocations%ROWTYPE;
BEGIN
  SELECT * INTO STRICT alloc FROM finance_payables_prepayment_allocations
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.allocation_id;

  IF NEW.reversal_date < alloc.allocation_date THEN
    RAISE EXCEPTION 'supplier advance allocation reversal % cannot precede allocation date', NEW.allocation_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_prepayment_allocation_reversals_guard
  BEFORE INSERT ON finance_payables_prepayment_allocation_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_payables_guard_prepayment_allocation_reversal();

CREATE FUNCTION finance_payables_prepayment_residual(
  t bigint,
  c bigint,
  prepayment bigint,
  day date,
  posting bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT CASE
    WHEN EXISTS (
      SELECT 1 FROM finance_payables_prepayment_reversals r
      WHERE r.tenant_id = t AND r.company_id = c AND r.prepayment_id = p.id
        AND r.reversal_date <= day AND r.entry_number <= posting
    ) THEN 0::numeric
    ELSE p.amount - COALESCE((
      SELECT sum(a.amount)
      FROM finance_payables_prepayment_allocations a
      WHERE a.tenant_id = t AND a.company_id = c AND a.prepayment_id = p.id
        AND a.allocation_date <= day AND a.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_prepayment_allocation_reversals r
          WHERE r.tenant_id = t AND r.company_id = c AND r.allocation_id = a.id
            AND r.reversal_date <= day AND r.entry_number <= posting
        )
    ), 0)
  END
  FROM finance_payables_prepayments p
  WHERE p.tenant_id = t AND p.company_id = c AND p.id = prepayment
$$;

CREATE FUNCTION finance_payables_prepayment_functional_residual(
  t bigint,
  c bigint,
  prepayment bigint,
  day date,
  posting bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT CASE
    WHEN EXISTS (
      SELECT 1 FROM finance_payables_prepayment_reversals r
      WHERE r.tenant_id = t AND r.company_id = c AND r.prepayment_id = p.id
        AND r.reversal_date <= day AND r.entry_number <= posting
    ) THEN 0::numeric
    ELSE p.functional_amount - COALESCE((
      SELECT sum(a.functional_advance_amount)
      FROM finance_payables_prepayment_allocations a
      WHERE a.tenant_id = t AND a.company_id = c AND a.prepayment_id = p.id
        AND a.allocation_date <= day AND a.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_prepayment_allocation_reversals r
          WHERE r.tenant_id = t AND r.company_id = c AND r.allocation_id = a.id
            AND r.reversal_date <= day AND r.entry_number <= posting
        )
    ), 0)
  END
  FROM finance_payables_prepayments p
  WHERE p.tenant_id = t AND p.company_id = c AND p.id = prepayment
$$;

CREATE FUNCTION finance_payables_prepayment_remaining(prepayment_id bigint)
RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT finance_payables_prepayment_residual(
    p.tenant_id, p.company_id, p.id, 'infinity'::date, 9223372036854775807
  )
  FROM finance_payables_prepayments p
  WHERE p.id = prepayment_id
$$;

CREATE FUNCTION finance_payables_prepayment_functional_remaining(prepayment_id bigint)
RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT finance_payables_prepayment_functional_residual(
    p.tenant_id, p.company_id, p.id, 'infinity'::date, 9223372036854775807
  )
  FROM finance_payables_prepayments p
  WHERE p.id = prepayment_id
$$;

CREATE OR REPLACE FUNCTION finance_payables_residual(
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
      FROM finance_payables_documents n
      WHERE n.tenant_id = t AND n.company_id = c
        AND n.corrects_document_id = d.id AND n.status = 'posted'
        AND n.document_date <= day AND n.entry_number <= posting
    ), 0)
  - COALESCE((
      SELECT sum(a.amount)
      FROM finance_payables_payment_allocations a
      JOIN finance_payables_payments p
        ON p.id = a.payment_id AND p.tenant_id = t AND p.company_id = c
      WHERE a.tenant_id = t AND a.company_id = c
        AND a.document_id = d.id
        AND p.payment_date <= day AND p.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_payments x
          WHERE x.tenant_id = t AND x.company_id = c
            AND x.reverses_payment_id = p.id
            AND x.payment_date <= day AND x.entry_number <= posting
        )
    ), 0)
  - COALESCE((
      SELECT sum(l.amount)
      FROM finance_payables_prepayment_allocation_lines l
      JOIN finance_payables_prepayment_allocations a
        ON a.id = l.allocation_id AND a.tenant_id = t AND a.company_id = c
      WHERE l.tenant_id = t AND l.company_id = c
        AND l.document_id = d.id
        AND a.allocation_date <= day AND a.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_prepayment_allocation_reversals x
          WHERE x.tenant_id = t AND x.company_id = c
            AND x.allocation_id = a.id
            AND x.reversal_date <= day AND x.entry_number <= posting
        )
    ), 0)
  - COALESCE((
      SELECT sum(CASE WHEN e.kind = 'reverse' THEN -e.amount ELSE e.amount END)
      FROM finance_payables_settlements e
      WHERE e.tenant_id = t AND e.company_id = c
        AND (e.credit_document_id = d.id OR e.target_document_id = d.id)
        AND e.effective_date <= day AND e.settlement_number <= settlement
        AND (e.entry_number IS NULL OR e.entry_number <= posting)
    ), 0)
  FROM finance_payables_documents d
  WHERE d.tenant_id = t AND d.company_id = c AND d.id = document
$$;

CREATE OR REPLACE FUNCTION finance_payables_functional_residual(
  t bigint,
  c bigint,
  document bigint,
  day date,
  posting bigint,
  settlement bigint
) RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT d.functional_total
  - COALESCE((
      SELECT sum(n.functional_total)
      FROM finance_payables_documents n
      WHERE n.tenant_id = t AND n.company_id = c
        AND n.corrects_document_id = d.id AND n.status = 'posted'
        AND n.document_date <= day AND n.entry_number <= posting
    ), 0)
  - COALESCE((
      SELECT sum(a.functional_booking_amount)
      FROM finance_payables_payment_allocations a
      JOIN finance_payables_payments p
        ON p.id = a.payment_id AND p.tenant_id = t AND p.company_id = c
      WHERE a.tenant_id = t AND a.company_id = c
        AND a.document_id = d.id
        AND p.payment_date <= day AND p.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_payments x
          WHERE x.tenant_id = t AND x.company_id = c
            AND x.reverses_payment_id = p.id
            AND x.payment_date <= day AND x.entry_number <= posting
        )
    ), 0)
  - COALESCE((
      SELECT sum(l.functional_settled_amount)
      FROM finance_payables_prepayment_allocation_lines l
      JOIN finance_payables_prepayment_allocations a
        ON a.id = l.allocation_id AND a.tenant_id = t AND a.company_id = c
      WHERE l.tenant_id = t AND l.company_id = c
        AND l.document_id = d.id
        AND a.allocation_date <= day AND a.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_prepayment_allocation_reversals x
          WHERE x.tenant_id = t AND x.company_id = c
            AND x.allocation_id = a.id
            AND x.reversal_date <= day AND x.entry_number <= posting
        )
    ), 0)
  - COALESCE((
      SELECT sum(
        CASE WHEN e.kind = 'reverse'
          THEN -(CASE WHEN e.credit_document_id = d.id THEN e.functional_credit_amount ELSE e.functional_target_amount END)
          ELSE  (CASE WHEN e.credit_document_id = d.id THEN e.functional_credit_amount ELSE e.functional_target_amount END)
        END
      )
      FROM finance_payables_settlements e
      WHERE e.tenant_id = t AND e.company_id = c
        AND (e.credit_document_id = d.id OR e.target_document_id = d.id)
        AND e.effective_date <= day AND e.settlement_number <= settlement
        AND (e.entry_number IS NULL OR e.entry_number <= posting)
    ), 0)
  FROM finance_payables_documents d
  WHERE d.tenant_id = t AND d.company_id = c AND d.id = document
$$;

CREATE FUNCTION finance_payables_check_prepayment_allocation() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  alloc finance_payables_prepayment_allocations%ROWTYPE;
  adv finance_payables_prepayments%ROWTYPE;
  sum_amount numeric;
  sum_func_adv numeric;
  sum_func_settled numeric;
  sum_fx numeric;
  line_count integer;
BEGIN
  IF TG_TABLE_NAME = 'finance_payables_prepayment_allocations' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.allocation_id;
  END IF;

  SELECT * INTO STRICT alloc FROM finance_payables_prepayment_allocations WHERE id = checked_id;
  SELECT * INTO STRICT adv FROM finance_payables_prepayments WHERE id = alloc.prepayment_id;

  IF EXISTS (
    SELECT 1 FROM finance_payables_prepayment_reversals r
    WHERE r.tenant_id = alloc.tenant_id AND r.company_id = alloc.company_id
      AND r.prepayment_id = adv.id
  ) THEN
    RAISE EXCEPTION 'supplier advance % is reversed and cannot be allocated', adv.id
      USING ERRCODE = 'check_violation';
  END IF;

  IF alloc.allocation_date < adv.payment_date THEN
    RAISE EXCEPTION 'supplier advance allocation % cannot precede payment date', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF alloc.currency_code <> adv.currency_code
    OR alloc.book_currency_code <> adv.book_currency_code THEN
    RAISE EXCEPTION 'supplier advance allocation % must match the advance currency', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  SELECT count(*)::integer,
         COALESCE(sum(amount), 0),
         COALESCE(sum(functional_advance_amount), 0),
         COALESCE(sum(functional_settled_amount), 0),
         COALESCE(sum(realized_fx_gain_loss), 0)
  INTO line_count, sum_amount, sum_func_adv, sum_func_settled, sum_fx
  FROM finance_payables_prepayment_allocation_lines
  WHERE allocation_id = checked_id;

  IF line_count = 0
    OR sum_amount <> alloc.amount
    OR sum_func_adv <> alloc.functional_advance_amount
    OR sum_func_settled <> alloc.functional_settled_amount
    OR sum_fx <> alloc.realized_fx_gain_loss THEN
    RAISE EXCEPTION 'supplier advance allocation % lines do not equal its totals', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF finance_payables_prepayment_remaining(adv.id) < 0
    OR finance_payables_prepayment_functional_remaining(adv.id) < 0 THEN
    RAISE EXCEPTION 'supplier advance allocation % exceeds the advance remaining balance', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_payables_prepayment_allocation_lines l
    JOIN finance_payables_documents d ON d.id = l.document_id
    WHERE l.allocation_id = checked_id
      AND (
        d.document_type <> 'bill'
        OR d.status <> 'posted'
        OR d.party_key <> adv.party_key
        OR d.currency_code <> adv.currency_code
        OR d.book_currency_code <> adv.book_currency_code
        OR l.currency_code <> adv.currency_code
        OR d.document_date > alloc.allocation_date
        OR finance_payables_residual(d.tenant_id, d.company_id, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) < 0
        OR finance_payables_functional_residual(d.tenant_id, d.company_id, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) < 0
      )
  ) THEN
    RAISE EXCEPTION 'supplier advance allocation % settles an invalid or over-allocated bill', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER fp_prepayment_allocations_guard
  AFTER INSERT ON finance_payables_prepayment_allocations
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_payables_check_prepayment_allocation();

CREATE CONSTRAINT TRIGGER fp_prepayment_allocation_lines_guard
  AFTER INSERT ON finance_payables_prepayment_allocation_lines
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_payables_check_prepayment_allocation();
