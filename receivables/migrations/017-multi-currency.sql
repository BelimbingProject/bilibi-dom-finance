-- Multi-currency provenance, functional-currency equivalents, realized FX
-- gain/loss tracking, and company-level FX gain/loss posting accounts for
-- Receivables documents, receipts, allocations, write-offs, opening items, and
-- opening credit settlements.

ALTER TABLE finance_receivables_setups
  ADD COLUMN realized_fx_gain_account_id bigint,
  ADD COLUMN realized_fx_loss_account_id bigint;

ALTER TABLE finance_receivables_setup_changes
  DROP CONSTRAINT finance_receivables_setup_changes_field,
  ADD CONSTRAINT finance_receivables_setup_changes_field
    CHECK (
      field IN (
        'receivable_account_id',
        'income_account_id',
        'cash_discount_account_id',
        'realized_fx_gain_account_id',
        'realized_fx_loss_account_id'
      )
    );

ALTER TABLE finance_receivables_documents
  ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
  ADD COLUMN functional_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) DEFAULT 1,
  ADD COLUMN rate_type varchar(32),
  ADD COLUMN functional_subtotal numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN functional_tax_total numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN functional_total numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN functional_settled_amount numeric(20, 4),
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_receivables_documents_currency_shape
    CHECK (
      currency_code ~ '^[A-Z]{3}$'
      AND functional_currency_code ~ '^[A-Z]{3}$'
      AND currency_minor_units BETWEEN 0 AND 4
      AND (rate_type IS NULL OR btrim(rate_type) <> '')
    ),
  ADD CONSTRAINT finance_receivables_documents_exchange_rate
    CHECK (
      functional_subtotal + functional_tax_total = functional_total
      AND (
        (
          currency_code = functional_currency_code
          AND exchange_rate IS NOT NULL
          AND exchange_rate = 1
          AND rate_type IS NULL
          AND functional_subtotal = subtotal
          AND functional_tax_total = tax_total
          AND functional_total = total
        )
        OR (
          currency_code <> functional_currency_code
          AND (
            (
              status <> 'issued'
              AND exchange_rate IS NULL
              AND functional_subtotal = 0
              AND functional_tax_total = 0
              AND functional_total = 0
            )
            OR (
              exchange_rate IS NOT NULL
              AND exchange_rate > 0
              AND functional_subtotal >= 0
              AND functional_tax_total >= 0
              AND functional_total >= 0
              AND (status <> 'issued' OR (total > 0 AND functional_total > 0))
            )
          )
        )
      )
    ),
  ADD CONSTRAINT finance_receivables_documents_credit_fx
    CHECK (
      (
        kind = 'credit_note'
        AND status = 'issued'
        AND functional_settled_amount IS NOT NULL
        AND functional_settled_amount > 0
        AND functional_total - functional_settled_amount = realized_fx_gain_loss
      )
      OR (
        (kind <> 'credit_note' OR status <> 'issued')
        AND functional_settled_amount IS NULL
        AND realized_fx_gain_loss = 0
      )
    );

ALTER TABLE finance_receivables_document_tax_lines
  ADD COLUMN functional_taxable_amount numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN functional_tax_amount numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_receivables_document_tax_lines_functional_amounts
    CHECK (functional_taxable_amount >= 0 AND functional_tax_amount >= 0);

ALTER TABLE finance_receivables_payments
  ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
  ADD COLUMN functional_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN rate_type varchar(32),
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD COLUMN functional_discount_total numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_receivables_payments_currency_shape
    CHECK (
      currency_code ~ '^[A-Z]{3}$'
      AND functional_currency_code ~ '^[A-Z]{3}$'
      AND currency_minor_units BETWEEN 0 AND 4
      AND (rate_type IS NULL OR btrim(rate_type) <> '')
    ),
  ADD CONSTRAINT finance_receivables_payments_exchange_rate
    CHECK (
      exchange_rate > 0
      AND functional_amount > 0
      AND functional_discount_total >= 0
      AND (
        currency_code <> functional_currency_code
        OR (
          exchange_rate = 1
          AND rate_type IS NULL
          AND functional_amount = amount
          AND functional_discount_total = discount_total
          AND realized_fx_gain_loss = 0
        )
      )
    );

ALTER TABLE finance_receivables_allocations
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN invoice_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_settled_amount numeric(20, 4) NOT NULL,
  ADD COLUMN functional_cash_received numeric(20, 4) NOT NULL,
  ADD COLUMN functional_discount_amount numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_receivables_allocations_fx_amounts
    CHECK (
      currency_code ~ '^[A-Z]{3}$'
      AND invoice_exchange_rate > 0
      AND exchange_rate > 0
      AND functional_settled_amount > 0
      AND functional_cash_received > 0
      AND functional_discount_amount >= 0
      AND functional_cash_received + functional_discount_amount - functional_settled_amount = realized_fx_gain_loss
    );

ALTER TABLE finance_receivables_write_offs
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL
    CONSTRAINT finance_receivables_write_offs_functional_amount CHECK (functional_amount > 0);

ALTER TABLE finance_receivables_write_off_events
  ADD COLUMN functional_amount numeric(20, 4),
  ADD CONSTRAINT finance_receivables_write_off_events_functional_amount
    CHECK (
      (event = 'approved' AND functional_amount IS NOT NULL AND functional_amount > 0)
      OR (event <> 'approved' AND functional_amount IS NULL)
    );

ALTER TABLE finance_receivables_settlements
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD COLUMN target_functional_amount numeric(20, 4),
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_receivables_settlements_fx_amounts
    CHECK (
      currency_code ~ '^[A-Z]{3}$'
      AND exchange_rate > 0
      AND functional_amount > 0
      AND (target_functional_amount IS NULL OR target_functional_amount > 0)
      AND (kind <> 'apply' OR target_functional_amount IS NOT NULL)
    );

ALTER TABLE finance_receivables_opening_items
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
  ADD COLUMN functional_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN transaction_original_total numeric(20, 4) NOT NULL,
  ADD COLUMN transaction_outstanding numeric(20, 4) NOT NULL,
  ADD COLUMN functional_original_total numeric(20, 4) NOT NULL,
  ADD COLUMN functional_outstanding numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_receivables_opening_items_currency_shape
    CHECK (
      currency_code ~ '^[A-Z]{3}$'
      AND functional_currency_code ~ '^[A-Z]{3}$'
      AND currency_minor_units BETWEEN 0 AND 4
    ),
  ADD CONSTRAINT finance_receivables_opening_items_fx_amounts
    CHECK (
      exchange_rate > 0
      AND transaction_outstanding > 0
      AND transaction_outstanding <= transaction_original_total
      AND functional_outstanding > 0
      AND functional_original_total >= functional_outstanding
      AND (
        currency_code <> functional_currency_code
        OR (
          exchange_rate = 1
          AND functional_original_total = transaction_original_total
          AND functional_outstanding = transaction_outstanding
        )
      )
    );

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

CREATE OR REPLACE FUNCTION finance_receivables_functional_outstanding(invoice_id bigint)
RETURNS numeric LANGUAGE sql STABLE AS $$
  SELECT finance_receivables_functional_residual(
    d.tenant_id, d.company_id, d.id, 'infinity'::date, 9223372036854775807, 9223372036854775807
  )
  FROM finance_receivables_documents d
  WHERE d.id = invoice_id
$$;

CREATE OR REPLACE FUNCTION finance_receivables_guard_document() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  credited finance_receivables_documents%ROWTYPE;
BEGIN
  IF OLD.status <> 'draft' THEN
    RAISE EXCEPTION 'finance receivables document % is %: it is never changed; issue a credit note',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.kind <> OLD.kind THEN
    RAISE EXCEPTION 'a finance receivables document keeps its company and kind'
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.status = 'discarded' THEN
    NEW.discarded_at := clock_timestamp() AT TIME ZONE 'UTC';
  ELSIF NEW.status = 'issued' THEN
    IF NEW.document_number IS DISTINCT FROM COALESCE(
      (SELECT max(document_number) FROM finance_receivables_documents
       WHERE series_id = NEW.series_id), 0) + 1 THEN
      RAISE EXCEPTION 'document % is not the next number in series %',
        NEW.document_number, NEW.series_id
        USING ERRCODE = 'check_violation';
    END IF;

    IF NOT EXISTS (SELECT 1 FROM finance_receivables_document_lines WHERE document_id = NEW.id)
      OR NEW.subtotal <> (SELECT sum(amount) FROM finance_receivables_document_lines
                          WHERE document_id = NEW.id)
      OR NEW.tax_total <> (SELECT sum(tax_amount) FROM finance_receivables_document_lines
                           WHERE document_id = NEW.id)
      OR NEW.tax_total <> COALESCE((SELECT sum(tax_amount)
                                    FROM finance_receivables_document_tax_lines
                                    WHERE document_id = NEW.id), 0)
      OR NEW.functional_tax_total <> COALESCE((SELECT sum(functional_tax_amount)
                                               FROM finance_receivables_document_tax_lines
                                               WHERE document_id = NEW.id), 0) THEN
      RAISE EXCEPTION 'document % totals do not equal its lines', NEW.id
        USING ERRCODE = 'check_violation';
    END IF;

    IF NEW.kind = 'credit_note' THEN
      SELECT * INTO credited FROM finance_receivables_documents
      WHERE id = NEW.credited_document_id;

      IF credited.kind <> 'invoice' OR credited.status <> 'issued'
        OR credited.customer_id <> NEW.customer_id THEN
        RAISE EXCEPTION 'a credit note credits an issued invoice of the same customer'
          USING ERRCODE = 'check_violation';
      END IF;

      IF NEW.currency_code <> credited.currency_code
        OR NEW.functional_currency_code <> credited.functional_currency_code THEN
        RAISE EXCEPTION 'a credit note uses the currency of its invoice'
          USING ERRCODE = 'check_violation';
      END IF;

      IF NEW.receivable_account_id IS DISTINCT FROM credited.receivable_account_id THEN
        RAISE EXCEPTION 'a credit note posts to the receivable account of its invoice'
          USING ERRCODE = 'check_violation';
      END IF;

      IF finance_receivables_outstanding(credited.id) < NEW.total
        OR finance_receivables_functional_outstanding(credited.id) < NEW.functional_settled_amount THEN
        RAISE EXCEPTION 'credit note % exceeds what invoice % still owes', NEW.id, credited.id
          USING ERRCODE = 'check_violation';
      END IF;
    END IF;

    NEW.issued_at := clock_timestamp() AT TIME ZONE 'UTC';
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_receivables_check_allocation() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM finance_receivables_documents d
    JOIN finance_receivables_payments p ON p.id = NEW.payment_id
    WHERE d.id = NEW.document_id AND d.kind = 'invoice' AND d.status = 'issued'
      AND d.customer_id = p.customer_id
      AND d.currency_code = p.currency_code
      AND d.functional_currency_code = p.functional_currency_code
      AND NEW.currency_code = p.currency_code
  ) THEN
    RAISE EXCEPTION 'a payment is allocated to an issued invoice of its customer in the same currency'
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_receivables_check_payment() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
BEGIN
  IF TG_TABLE_NAME = 'finance_receivables_payments' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.payment_id;
  END IF;

  IF (SELECT p.amount - COALESCE(sum(a.cash_received), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.amount) <> 0 THEN
    RAISE EXCEPTION 'payment % cash allocations do not equal its amount', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT p.discount_total - COALESCE(sum(a.discount_amount), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.discount_total) <> 0 THEN
    RAISE EXCEPTION 'payment % discount allocations do not equal its discount_total', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT p.functional_amount - COALESCE(sum(a.functional_cash_received), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.functional_amount) <> 0 THEN
    RAISE EXCEPTION 'payment % functional cash allocations do not equal its functional_amount', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT p.functional_discount_total - COALESCE(sum(a.functional_discount_amount), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.functional_discount_total) <> 0 THEN
    RAISE EXCEPTION 'payment % functional discount allocations do not equal its functional_discount_total', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT p.realized_fx_gain_loss - COALESCE(sum(a.realized_fx_gain_loss), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.realized_fx_gain_loss) <> 0 THEN
    RAISE EXCEPTION 'payment % FX gain/loss allocations do not equal its realized_fx_gain_loss', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_receivables_allocations a
    WHERE a.payment_id = checked_id
      AND (
        finance_receivables_outstanding(a.document_id) < 0
        OR finance_receivables_functional_outstanding(a.document_id) < 0
      )
  ) THEN
    RAISE EXCEPTION 'payment % settles an invoice beyond what it owes', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE OR REPLACE FUNCTION finance_receivables_settlement_shape() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  credit_doc finance_receivables_documents%ROWTYPE;
  target_doc finance_receivables_documents%ROWTYPE;
BEGIN
  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR UPDATE;
  IF NEW.settlement_number <> (
    SELECT COALESCE(max(settlement_number), 0) + 1
    FROM finance_receivables_settlements
    WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id
  ) THEN
    RAISE EXCEPTION 'settlement number must be next for this company' USING ERRCODE = 'check_violation';
  END IF;
  IF NOT EXISTS (
    SELECT 1 FROM finance_receivables_opening_items i
    WHERE i.tenant_id = NEW.tenant_id AND i.company_id = NEW.company_id
      AND i.id = NEW.credit_item_id AND i.document_id = NEW.credit_document_id
      AND i.source_facts->>'item_kind' = 'customer_credit'
  ) THEN
    RAISE EXCEPTION 'settlement requires an opening credit source' USING ERRCODE = 'check_violation';
  END IF;
  SELECT * INTO STRICT credit_doc
  FROM finance_receivables_documents
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.credit_document_id;
  IF NEW.currency_code <> credit_doc.currency_code THEN
    RAISE EXCEPTION 'settlement must use the opening credit currency' USING ERRCODE = 'check_violation';
  END IF;
  IF NEW.target_document_id IS NOT NULL THEN
    SELECT * INTO STRICT target_doc
    FROM finance_receivables_documents
    WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.target_document_id;
    IF target_doc.currency_code <> credit_doc.currency_code
      OR target_doc.functional_currency_code <> credit_doc.functional_currency_code THEN
      RAISE EXCEPTION 'credit application requires a target invoice in the same currency'
        USING ERRCODE = 'check_violation';
    END IF;
  END IF;
  IF NEW.kind = 'reverse' AND NOT EXISTS (
    SELECT 1 FROM finance_receivables_settlements e
    WHERE e.tenant_id = NEW.tenant_id AND e.company_id = NEW.company_id
      AND e.id = NEW.reverses_settlement_id AND e.kind <> 'reverse'
      AND e.settlement_number < NEW.settlement_number
      AND e.credit_item_id = NEW.credit_item_id
      AND e.credit_document_id = NEW.credit_document_id
      AND e.target_document_id IS NOT DISTINCT FROM NEW.target_document_id
      AND e.cash_account_id IS NOT DISTINCT FROM NEW.cash_account_id
      AND e.amount = NEW.amount
      AND e.currency_code = NEW.currency_code
      AND e.functional_amount = NEW.functional_amount
      AND e.target_functional_amount IS NOT DISTINCT FROM NEW.target_functional_amount
      AND e.effective_date <= NEW.effective_date
      AND (e.entry_id IS NULL) = (NEW.entry_id IS NULL)
  ) THEN
    RAISE EXCEPTION 'reversal must restore its original settlement' USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END
$$;
