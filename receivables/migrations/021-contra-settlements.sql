-- Contra settlements on Receivables invoices and their reversals.

CREATE TABLE finance_receivables_contra_settlements (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  contra_id bigint NOT NULL CHECK (contra_id > 0),
  contra_number bigint NOT NULL CHECK (contra_number > 0),
  contra_reference varchar(64) NOT NULL CHECK (length(btrim(contra_reference)) > 0),
  contra_date date NOT NULL,
  document_id bigint NOT NULL,
  customer_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  currency_minor_units smallint NOT NULL CHECK (currency_minor_units BETWEEN 0 AND 4),
  functional_currency_code varchar(3) NOT NULL CHECK (functional_currency_code ~ '^[A-Z]{3}$'),
  invoice_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1 CHECK (invoice_exchange_rate > 0),
  amount numeric(20, 4) NOT NULL CHECK (amount > 0),
  functional_settled_amount numeric(20, 4) NOT NULL CHECK (functional_settled_amount > 0),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CHECK (ledger_entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (contra_id, company_id),
  UNIQUE (id, company_id),
  FOREIGN KEY (document_id, company_id) REFERENCES finance_receivables_documents(id, company_id),
  FOREIGN KEY (customer_id, company_id) REFERENCES finance_receivables_customers(id, company_id)
);

CREATE INDEX finance_receivables_contra_settlements_document
  ON finance_receivables_contra_settlements (tenant_id, company_id, document_id, contra_date, id);

CREATE TRIGGER finance_receivables_contra_settlements_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_contra_settlements
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_contra_settlements_retain
  BEFORE TRUNCATE ON finance_receivables_contra_settlements
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TABLE finance_receivables_contra_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  contra_settlement_id bigint NOT NULL,
  contra_id bigint NOT NULL CHECK (contra_id > 0),
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CHECK (length(btrim(reason)) > 0),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CHECK (ledger_entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (contra_settlement_id),
  UNIQUE (contra_id, company_id),
  FOREIGN KEY (contra_settlement_id, company_id) REFERENCES finance_receivables_contra_settlements(id, company_id)
);

CREATE TRIGGER finance_receivables_contra_reversals_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_contra_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE TRIGGER finance_receivables_contra_reversals_retain
  BEFORE TRUNCATE ON finance_receivables_contra_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE FUNCTION finance_receivables_guard_contra_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  cs finance_receivables_contra_settlements%ROWTYPE;
BEGIN
  SELECT * INTO STRICT cs FROM finance_receivables_contra_settlements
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

CREATE TRIGGER finance_receivables_contra_reversals_guard
  BEFORE INSERT ON finance_receivables_contra_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_guard_contra_reversal();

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
        SELECT sum(cs.amount)
        FROM finance_receivables_contra_settlements cs
        WHERE cs.tenant_id = t AND cs.company_id = c AND cs.document_id = d.id
          AND cs.contra_date <= day AND cs.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_contra_reversals cr
            WHERE cr.tenant_id = t AND cr.company_id = c AND cr.contra_settlement_id = cs.id
              AND cr.reversal_date <= day AND cr.ledger_entry_number <= posting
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
        SELECT sum(cs.functional_settled_amount)
        FROM finance_receivables_contra_settlements cs
        WHERE cs.tenant_id = t AND cs.company_id = c AND cs.document_id = d.id
          AND cs.contra_date <= day AND cs.ledger_entry_number <= posting
          AND NOT EXISTS (
            SELECT 1 FROM finance_receivables_contra_reversals cr
            WHERE cr.tenant_id = t AND cr.company_id = c AND cr.contra_settlement_id = cs.id
              AND cr.reversal_date <= day AND cr.ledger_entry_number <= posting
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

CREATE FUNCTION finance_receivables_check_contra_settlement() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  d finance_receivables_documents%ROWTYPE;
BEGIN
  SELECT * INTO STRICT d FROM finance_receivables_documents
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.document_id;

  IF d.kind <> 'invoice'
    OR d.status <> 'issued'
    OR d.customer_id <> NEW.customer_id
    OR d.currency_code <> NEW.currency_code
    OR d.functional_currency_code <> NEW.functional_currency_code
    OR d.issue_date > NEW.contra_date
    OR finance_receivables_outstanding(d.id) < 0
    OR finance_receivables_functional_outstanding(d.id) < 0 THEN
    RAISE EXCEPTION 'contra settlement % settles an invalid or over-settled invoice', NEW.id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER fr_contra_settlements_guard
  AFTER INSERT ON finance_receivables_contra_settlements
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_check_contra_settlement();
