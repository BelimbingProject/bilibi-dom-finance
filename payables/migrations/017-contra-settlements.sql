-- Contra settlements on Payables bills and their reversals.

CREATE TABLE finance_payables_contra_settlements (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  contra_id bigint NOT NULL CHECK (contra_id > 0),
  contra_number bigint NOT NULL CHECK (contra_number > 0),
  contra_reference varchar(64) NOT NULL CHECK (length(btrim(contra_reference)) > 0),
  contra_date date NOT NULL,
  document_id bigint NOT NULL,
  vendor_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  currency_minor_units smallint NOT NULL CHECK (currency_minor_units BETWEEN 0 AND 4),
  book_currency_code varchar(3) NOT NULL CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  bill_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1 CHECK (bill_exchange_rate > 0),
  amount numeric(20, 4) NOT NULL CHECK (amount > 0),
  functional_settled_amount numeric(20, 4) NOT NULL CHECK (functional_settled_amount > 0),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CHECK (entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (contra_id, company_id),
  UNIQUE (id, company_id),
  FOREIGN KEY (document_id, company_id) REFERENCES finance_payables_documents(id, company_id),
  FOREIGN KEY (tenant_id, company_id, vendor_id) REFERENCES finance_payables_vendors(tenant_id, company_id, id)
);

CREATE INDEX finance_payables_contra_settlements_document
  ON finance_payables_contra_settlements (tenant_id, company_id, document_id, contra_date, id);

CREATE TRIGGER finance_payables_contra_settlements_kept
  BEFORE UPDATE OR DELETE ON finance_payables_contra_settlements
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_contra_settlements_retain
  BEFORE TRUNCATE ON finance_payables_contra_settlements
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TABLE finance_payables_contra_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  contra_settlement_id bigint NOT NULL,
  contra_id bigint NOT NULL CHECK (contra_id > 0),
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CHECK (length(btrim(reason)) > 0),
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL CHECK (entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (contra_settlement_id),
  UNIQUE (contra_id, company_id),
  FOREIGN KEY (contra_settlement_id, company_id) REFERENCES finance_payables_contra_settlements(id, company_id)
);

CREATE TRIGGER finance_payables_contra_reversals_kept
  BEFORE UPDATE OR DELETE ON finance_payables_contra_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_contra_reversals_retain
  BEFORE TRUNCATE ON finance_payables_contra_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE FUNCTION finance_payables_guard_contra_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  cs finance_payables_contra_settlements%ROWTYPE;
BEGIN
  SELECT * INTO STRICT cs FROM finance_payables_contra_settlements
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.contra_settlement_id;

  IF NEW.contra_id <> cs.contra_id THEN
    RAISE EXCEPTION 'contra reversal % does not match contra %', NEW.contra_id, cs.contra_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF NEW.reversal_date < cs.contra_date THEN
    RAISE EXCEPTION 'contra reversal % cannot precede contra date', NEW.contra_settlement_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_contra_reversals_guard
  BEFORE INSERT ON finance_payables_contra_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_payables_guard_contra_reversal();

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
      SELECT sum(cs.amount)
      FROM finance_payables_contra_settlements cs
      WHERE cs.tenant_id = t AND cs.company_id = c
        AND cs.document_id = d.id
        AND cs.contra_date <= day AND cs.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_contra_reversals cr
          WHERE cr.tenant_id = t AND cr.company_id = c
            AND cr.contra_settlement_id = cs.id
            AND cr.reversal_date <= day AND cr.entry_number <= posting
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
      SELECT sum(cs.functional_settled_amount)
      FROM finance_payables_contra_settlements cs
      WHERE cs.tenant_id = t AND cs.company_id = c
        AND cs.document_id = d.id
        AND cs.contra_date <= day AND cs.entry_number <= posting
        AND NOT EXISTS (
          SELECT 1 FROM finance_payables_contra_reversals cr
          WHERE cr.tenant_id = t AND cr.company_id = c
            AND cr.contra_settlement_id = cs.id
            AND cr.reversal_date <= day AND cr.entry_number <= posting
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

CREATE FUNCTION finance_payables_check_contra_settlement() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  d finance_payables_documents%ROWTYPE;
BEGIN
  SELECT * INTO STRICT d FROM finance_payables_documents
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.document_id;

  IF d.document_type <> 'bill'
    OR d.status <> 'posted'
    OR d.party_key <> ('vendor:' || NEW.vendor_id::text)
    OR d.currency_code <> NEW.currency_code
    OR d.book_currency_code <> NEW.book_currency_code
    OR d.document_date > NEW.contra_date
    OR finance_payables_residual(d.tenant_id, d.company_id, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) < 0
    OR finance_payables_functional_residual(d.tenant_id, d.company_id, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807) < 0 THEN
    RAISE EXCEPTION 'contra settlement % settles an invalid or over-settled bill', NEW.id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER fp_contra_settlements_guard
  AFTER INSERT ON finance_payables_contra_settlements
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_payables_check_contra_settlement();
