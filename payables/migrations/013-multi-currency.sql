-- Multi-currency provenance, functional-currency equivalents, realized FX
-- gain/loss tracking, and configurable company FX accounts for Payables.
-- Ledger account IDs deliberately have no foreign keys; the facade validates
-- them on the company chart.

ALTER TABLE finance_payables_settings
  ADD COLUMN realized_fx_gain_account_id bigint,
  ADD COLUMN realized_fx_loss_account_id bigint;

ALTER TABLE finance_payables_settings_changes
  ADD COLUMN old_realized_fx_gain_account_id bigint,
  ADD COLUMN new_realized_fx_gain_account_id bigint,
  ADD COLUMN old_realized_fx_loss_account_id bigint,
  ADD COLUMN new_realized_fx_loss_account_id bigint;

ALTER TABLE finance_payables_documents
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_total_net numeric(20, 4) NOT NULL,
  ADD COLUMN functional_total_tax numeric(20, 4) NOT NULL,
  ADD COLUMN functional_total numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_documents_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_payables_documents_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  ADD CONSTRAINT finance_payables_documents_functional_totals
    CHECK (functional_total_net > 0 AND functional_total_tax >= 0
      AND functional_total = functional_total_net + functional_total_tax
      AND (currency_code <> book_currency_code
           OR (functional_total_net = total_net
               AND functional_total_tax = total_tax
               AND functional_total = total)));

ALTER TABLE finance_payables_document_lines
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_document_lines_functional_amount
    CHECK (functional_amount > 0);

ALTER TABLE finance_payables_document_tax_lines
  ADD COLUMN functional_taxable_amount numeric(20, 4) NOT NULL,
  ADD COLUMN functional_tax_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_document_tax_lines_functional_amounts
    CHECK (functional_taxable_amount > 0 AND functional_tax_amount >= 0);

CREATE OR REPLACE FUNCTION finance_payables_document_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  stamp timestamp := clock_timestamp() AT TIME ZONE 'UTC';
  last_hold bigint;
  posting bigint;
BEGIN
  IF NOT ((OLD.status = 'draft' AND NEW.status IN ('approved', 'voided'))
          OR (OLD.status = 'approved' AND NEW.status IN ('posted', 'held', 'voided'))
          OR (OLD.status = 'held' AND NEW.status IN ('posted', 'voided'))) THEN
    RAISE EXCEPTION 'payables document % cannot go from % to %; post a debit note',
      OLD.id, OLD.status, NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF ROW(NEW.tenant_id, NEW.company_id, NEW.document_type, NEW.corrects_document_id,
         NEW.party_key, NEW.party_name, NEW.party_tax_id, NEW.party_registration_id,
         NEW.party_address, NEW.party_document_number, NEW.document_date, NEW.due_date,
         NEW.currency_code, NEW.book_currency_code, NEW.exchange_rate,
         NEW.description, NEW.total_net, NEW.total_tax, NEW.total,
         NEW.functional_total_net, NEW.functional_total_tax, NEW.functional_total,
         NEW.created_by_user_id, NEW.created_by_impersonator_id, NEW.created_at)
       IS DISTINCT FROM
     ROW(OLD.tenant_id, OLD.company_id, OLD.document_type, OLD.corrects_document_id,
         OLD.party_key, OLD.party_name, OLD.party_tax_id, OLD.party_registration_id,
         OLD.party_address, OLD.party_document_number, OLD.document_date, OLD.due_date,
         OLD.currency_code, OLD.book_currency_code, OLD.exchange_rate,
         OLD.description, OLD.total_net, OLD.total_tax, OLD.total,
         OLD.functional_total_net, OLD.functional_total_tax, OLD.functional_total,
         OLD.created_by_user_id, OLD.created_by_impersonator_id, OLD.created_at)
    OR (NEW.status <> 'approved'
        AND ROW(NEW.approved_by_user_id, NEW.approved_by_impersonator_id)
            IS DISTINCT FROM ROW(OLD.approved_by_user_id, OLD.approved_by_impersonator_id))
    OR (NEW.status <> 'posted'
        AND ROW(NEW.posted_by_user_id, NEW.posted_by_impersonator_id,
                NEW.payable_account_id, NEW.entry_id, NEW.entry_number)
            IS DISTINCT FROM
            ROW(OLD.posted_by_user_id, OLD.posted_by_impersonator_id,
                OLD.payable_account_id, OLD.entry_id, OLD.entry_number))
    OR (NEW.status <> 'voided'
        AND ROW(NEW.voided_by_user_id, NEW.voided_by_impersonator_id, NEW.void_reason)
            IS DISTINCT FROM
            ROW(OLD.voided_by_user_id, OLD.voided_by_impersonator_id, OLD.void_reason)) THEN
    RAISE EXCEPTION 'payables document % keeps what was recorded; only its status moves',
      OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.approved_at := OLD.approved_at;
  NEW.posted_at := OLD.posted_at;
  NEW.document_number := OLD.document_number;
  NEW.voided_at := OLD.voided_at;

  IF NEW.status = 'approved' THEN
    NEW.approved_at := stamp;
  ELSIF NEW.status = 'posted' THEN
    IF OLD.document_type = 'bill' AND EXISTS (
      SELECT 1 FROM finance_payables_document_lines
      WHERE document_id = OLD.id AND order_line_id IS NOT NULL
    ) THEN
      SELECT id INTO posting FROM finance_payables_match_events
      WHERE document_id = OLD.id AND event = 'posted'
        AND pg_xact_status(((pg_current_xact_id()::text::bigint >> 32 << 32) | xmin::text::bigint)::text::xid8) = 'in progress'
      ORDER BY id DESC LIMIT 1;

      IF posting IS NULL THEN
        RAISE EXCEPTION 'payables document % names order lines: it posts with its match record',
          OLD.id
          USING ERRCODE = 'restrict_violation';
      END IF;

      IF OLD.status = 'held' THEN
        SELECT max(id) INTO last_hold FROM finance_payables_match_events
        WHERE document_id = OLD.id AND event = 'held';

        IF NOT EXISTS (
          SELECT 1 FROM finance_payables_match_events
          WHERE document_id = OLD.id AND event = 'exception_approved' AND id > last_hold
        ) AND EXISTS (
          SELECT 1 FROM finance_payables_match_exceptions x
          JOIN finance_payables_match_lines l ON l.id = x.match_line_id
          WHERE l.event_id = posting
        ) THEN
          RAISE EXCEPTION 'payables document % is held: its match exceptions are not approved',
            OLD.id
            USING ERRCODE = 'restrict_violation';
        END IF;
      END IF;
    END IF;

    NEW.posted_at := stamp;
    NEW.document_number := COALESCE(
      (SELECT max(document_number) FROM finance_payables_documents
       WHERE company_id = NEW.company_id AND document_type = NEW.document_type), 0) + 1;
  ELSIF NEW.status = 'voided' THEN
    NEW.voided_at := stamp;
  END IF;

  RETURN NEW;
END
$$;

ALTER TABLE finance_payables_payment_requests
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_payment_requests_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_payables_payment_requests_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  ADD CONSTRAINT finance_payables_payment_requests_functional_amount
    CHECK (functional_amount > 0 AND (currency_code <> book_currency_code OR functional_amount = amount));

ALTER TABLE finance_payables_payments
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_payables_payments_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_payables_payments_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  ADD CONSTRAINT finance_payables_payments_functional_amount
    CHECK (functional_amount > 0
      AND (currency_code <> book_currency_code
           OR (functional_amount = amount AND realized_fx_gain_loss = 0)));

ALTER TABLE finance_payables_payment_allocations
  ADD COLUMN functional_booking_amount numeric(20, 4) NOT NULL,
  ADD COLUMN functional_settlement_amount numeric(20, 4) NOT NULL,
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_payables_payment_allocations_functional
    CHECK (functional_booking_amount > 0 AND functional_settlement_amount > 0
      AND functional_booking_amount - functional_settlement_amount = realized_fx_gain_loss);

CREATE OR REPLACE FUNCTION finance_payables_check_payment() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  payment record;
  allocated numeric;
  settled_functional numeric;
  fx_total numeric;
BEGIN
  IF TG_TABLE_NAME = 'finance_payables_payments' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.payment_id;
  END IF;

  SELECT amount, functional_amount, realized_fx_gain_loss, reverses_payment_id INTO payment
  FROM finance_payables_payments WHERE id = checked_id;

  SELECT COALESCE(sum(amount), 0),
         COALESCE(sum(functional_settlement_amount), 0),
         COALESCE(sum(realized_fx_gain_loss), 0)
  INTO allocated, settled_functional, fx_total
  FROM finance_payables_payment_allocations WHERE payment_id = checked_id;

  IF payment.reverses_payment_id IS NULL THEN
    IF allocated <> payment.amount THEN
      RAISE EXCEPTION 'payment % allocations differ from its amount', checked_id
        USING ERRCODE = 'check_violation';
    END IF;
    IF settled_functional <> payment.functional_amount THEN
      RAISE EXCEPTION 'payment % allocation functional amounts differ from its functional amount', checked_id
        USING ERRCODE = 'check_violation';
    END IF;
    IF fx_total <> payment.realized_fx_gain_loss THEN
      RAISE EXCEPTION 'payment % allocation FX gain/loss differs from payment FX gain/loss', checked_id
        USING ERRCODE = 'check_violation';
    END IF;
  END IF;

  IF payment.reverses_payment_id IS NOT NULL AND allocated <> 0 THEN
    RAISE EXCEPTION 'payment reversal % takes no allocations', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE OR REPLACE FUNCTION finance_payables_payment_request_decided() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.event = 'posted' AND NOT EXISTS (
    SELECT 1
    FROM finance_payables_payment_requests r
    JOIN finance_payables_payments p ON p.id = NEW.payment_id AND p.company_id = r.company_id
    WHERE r.id = NEW.request_id AND r.company_id = NEW.company_id
      AND p.reverses_payment_id IS NULL
      AND p.party_key = r.party_key AND p.payment_date = r.payment_date
      AND p.paid_from_account_id = r.paid_from_account_id AND p.amount = r.amount
      AND p.currency_code = r.currency_code AND p.book_currency_code = r.book_currency_code
      AND p.exchange_rate = r.exchange_rate AND p.functional_amount = r.functional_amount
  ) THEN
    RAISE EXCEPTION 'payment request % is posted only by a payment of what it requested',
      NEW.request_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.occurred_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;

ALTER TABLE finance_payables_opening_items
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_outstanding numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_opening_items_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_payables_opening_items_exchange_rate
    CHECK (exchange_rate > 0),
  ADD CONSTRAINT finance_payables_opening_items_functional_outstanding
    CHECK (functional_outstanding > 0);

ALTER TABLE finance_payables_settlements
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_credit_amount numeric(20, 4) NOT NULL,
  ADD COLUMN functional_target_amount numeric(20, 4),
  ADD COLUMN functional_cash_amount numeric(20, 4),
  ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_payables_settlements_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_payables_settlements_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_payables_settlements_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  ADD CONSTRAINT finance_payables_settlements_functional
    CHECK (functional_credit_amount > 0
      AND (target_document_id IS NULL) = (functional_target_amount IS NULL)
      AND (cash_account_id IS NULL) = (functional_cash_amount IS NULL)
      AND (functional_target_amount IS NULL OR functional_target_amount > 0)
      AND (functional_cash_amount IS NULL OR functional_cash_amount > 0)
      AND (currency_code <> book_currency_code
           OR (functional_credit_amount = amount
               AND (functional_target_amount IS NULL OR functional_target_amount = amount)
               AND (functional_cash_amount IS NULL OR functional_cash_amount = amount)
               AND realized_fx_gain_loss = 0)));

CREATE OR REPLACE FUNCTION finance_payables_settlement_shape() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM id FROM companies WHERE tenant_id=NEW.tenant_id AND id=NEW.company_id FOR UPDATE;
  IF NEW.settlement_number<>(SELECT COALESCE(max(settlement_number),0)+1 FROM finance_payables_settlements WHERE tenant_id=NEW.tenant_id AND company_id=NEW.company_id) THEN
    RAISE EXCEPTION 'settlement number must be next for this company' USING ERRCODE='check_violation';
  END IF;
  IF NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i WHERE i.tenant_id=NEW.tenant_id AND i.company_id=NEW.company_id AND i.id=NEW.credit_item_id AND i.document_id=NEW.credit_document_id AND i.source_facts->>'item_kind'='supplier_credit') THEN
    RAISE EXCEPTION 'settlement requires an opening credit source' USING ERRCODE='check_violation';
  END IF;
  IF NEW.kind='reverse' AND NOT EXISTS(
    SELECT 1 FROM finance_payables_settlements e
    WHERE e.tenant_id=NEW.tenant_id AND e.company_id=NEW.company_id
      AND e.id=NEW.reverses_settlement_id AND e.kind<>'reverse'
      AND e.settlement_number<NEW.settlement_number
      AND e.credit_item_id=NEW.credit_item_id
      AND e.credit_document_id=NEW.credit_document_id
      AND e.target_document_id IS NOT DISTINCT FROM NEW.target_document_id
      AND e.cash_account_id IS NOT DISTINCT FROM NEW.cash_account_id
      AND e.amount=NEW.amount
      AND e.currency_code=NEW.currency_code
      AND e.book_currency_code=NEW.book_currency_code
      AND e.exchange_rate=NEW.exchange_rate
      AND e.functional_credit_amount=NEW.functional_credit_amount
      AND e.functional_target_amount IS NOT DISTINCT FROM NEW.functional_target_amount
      AND e.functional_cash_amount IS NOT DISTINCT FROM NEW.functional_cash_amount
      AND e.realized_fx_gain_loss=NEW.realized_fx_gain_loss
      AND e.effective_date<=NEW.effective_date
      AND (e.entry_id IS NULL)=(NEW.entry_id IS NULL)
  ) THEN
    RAISE EXCEPTION 'reversal must restore its original settlement' USING ERRCODE='check_violation';
  END IF;
  RETURN NEW;
END $$;

ALTER TABLE finance_payables_payment_batches
  ADD COLUMN functional_total_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_payment_batches_functional_total_amount
    CHECK (functional_total_amount > 0);

ALTER TABLE finance_payables_payment_batch_items
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_payables_payment_batch_items_fx
    CHECK (exchange_rate > 0 AND functional_amount > 0);

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  stamp timestamptz := clock_timestamp();
BEGIN
  IF NOT ((OLD.status = 'draft' AND NEW.status IN ('exported', 'cancelled'))
          OR (OLD.status = 'exported' AND NEW.status IN ('confirmed', 'cancelled'))) THEN
    RAISE EXCEPTION 'payment batch % cannot move from % to %',
      OLD.id, OLD.status, NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF ROW(NEW.tenant_id, NEW.company_id, NEW.batch_number, NEW.payment_date,
         NEW.paid_from_account_id, NEW.currency_code, NEW.format_key,
         NEW.reference, NEW.description, NEW.item_count, NEW.total_amount,
         NEW.functional_total_amount,
         NEW.created_by_user_id, NEW.created_by_impersonator_id, NEW.created_at)
       IS DISTINCT FROM
     ROW(OLD.tenant_id, OLD.company_id, OLD.batch_number, OLD.payment_date,
         OLD.paid_from_account_id, OLD.currency_code, OLD.format_key,
         OLD.reference, OLD.description, OLD.item_count, OLD.total_amount,
         OLD.functional_total_amount,
         OLD.created_by_user_id, OLD.created_by_impersonator_id, OLD.created_at) THEN
    RAISE EXCEPTION 'payment batch % keeps its recorded header; only its status moves',
      OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF OLD.export_artifact_id IS NOT NULL
     AND ROW(NEW.export_artifact_id, NEW.export_file_name, NEW.export_content_type,
             NEW.export_byte_size, NEW.export_sha256,
             NEW.exported_by_user_id, NEW.exported_by_impersonator_id)
         IS DISTINCT FROM
         ROW(OLD.export_artifact_id, OLD.export_file_name, OLD.export_content_type,
             OLD.export_byte_size, OLD.export_sha256,
             OLD.exported_by_user_id, OLD.exported_by_impersonator_id) THEN
    RAISE EXCEPTION 'payment batch % keeps its exported artifact evidence',
      OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.exported_at := OLD.exported_at;
  NEW.confirmed_at := OLD.confirmed_at;
  NEW.cancelled_at := OLD.cancelled_at;

  IF NEW.status = 'exported' THEN
    NEW.exported_at := stamp;
  ELSIF NEW.status = 'confirmed' THEN
    NEW.confirmed_at := stamp;
  ELSIF NEW.status = 'cancelled' THEN
    NEW.cancelled_at := stamp;
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_item_recorded() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  batch record;
  payment record;
BEGIN
  IF NEW.status <> 'pending' THEN
    RAISE EXCEPTION 'a payment batch item is recorded as pending'
      USING ERRCODE = 'restrict_violation';
  END IF;

  SELECT id, status, paid_from_account_id, currency_code,
         (pg_xact_status(((pg_current_xact_id()::text::bigint >> 32 << 32) | xmin::text::bigint)::text::xid8) = 'in progress') AS current_tx
  INTO batch
  FROM finance_payables_payment_batches
  WHERE id = NEW.batch_id AND tenant_id = NEW.tenant_id AND company_id = NEW.company_id;

  IF NOT FOUND OR batch.status <> 'draft' OR NOT batch.current_tx THEN
    RAISE EXCEPTION 'payment batch % is already recorded: items cannot be added',
      NEW.batch_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  SELECT p.id, p.party_key, p.paid_from_account_id, p.amount, p.currency_code,
         p.exchange_rate, p.functional_amount, p.reverses_payment_id
  INTO payment
  FROM finance_payables_payments p
  WHERE p.id = NEW.payment_id AND p.tenant_id = NEW.tenant_id AND p.company_id = NEW.company_id;

  IF NOT FOUND OR payment.reverses_payment_id IS NOT NULL THEN
    RAISE EXCEPTION 'payment % is not an original supplier payment of this company',
      NEW.payment_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_payables_payments r
    WHERE r.tenant_id = NEW.tenant_id AND r.company_id = NEW.company_id AND r.reverses_payment_id = NEW.payment_id
  ) THEN
    RAISE EXCEPTION 'payment % is already reversed and cannot join a batch',
      NEW.payment_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NOT EXISTS (
    SELECT 1 FROM finance_payables_payment_request_events e
    WHERE e.tenant_id = NEW.tenant_id
      AND e.company_id = NEW.company_id
      AND e.request_id = NEW.request_id
      AND e.event = 'posted'
      AND e.payment_id = NEW.payment_id
  ) THEN
    RAISE EXCEPTION 'payment % does not match decided payment request %',
      NEW.payment_id, NEW.request_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF payment.paid_from_account_id <> batch.paid_from_account_id
     OR payment.currency_code <> batch.currency_code
     OR NEW.currency_code <> batch.currency_code
     OR payment.amount <> NEW.amount
     OR payment.exchange_rate <> NEW.exchange_rate
     OR payment.functional_amount <> NEW.functional_amount
     OR payment.party_key <> NEW.party_key THEN
    RAISE EXCEPTION 'payment % facts differ from payment batch %',
      NEW.payment_id, NEW.batch_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_item_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT ((OLD.status = 'pending' AND NEW.status IN ('exported', 'cancelled'))
          OR (OLD.status = 'exported' AND NEW.status IN ('accepted', 'rejected', 'cancelled'))) THEN
    RAISE EXCEPTION 'payment batch item % cannot move from % to %',
      OLD.id, OLD.status, NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF ROW(NEW.tenant_id, NEW.company_id, NEW.batch_id, NEW.line_number,
         NEW.request_id, NEW.payment_id, NEW.party_key, NEW.party_code,
         NEW.party_name, NEW.amount, NEW.currency_code, NEW.exchange_rate,
         NEW.functional_amount, NEW.payment_reference)
       IS DISTINCT FROM
     ROW(OLD.tenant_id, OLD.company_id, OLD.batch_id, OLD.line_number,
         OLD.request_id, OLD.payment_id, OLD.party_key, OLD.party_code,
         OLD.party_name, OLD.amount, OLD.currency_code, OLD.exchange_rate,
         OLD.functional_amount, OLD.payment_reference) THEN
    RAISE EXCEPTION 'payment batch item % keeps its recorded payment snapshot',
      OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.status IN ('accepted', 'rejected') THEN
    NEW.confirmed_at := clock_timestamp();
  ELSE
    NEW.confirmed_at := OLD.confirmed_at;
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_payables_check_payment_batch() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  batch record;
  items_count integer;
  items_total numeric;
  items_functional_total numeric;
  accepted integer;
  rejected integer;
BEGIN
  IF TG_TABLE_NAME = 'finance_payables_payment_batches' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.batch_id;
  END IF;

  SELECT id, status, format_key, item_count, total_amount, functional_total_amount,
         accepted_count, rejected_count
  INTO batch
  FROM finance_payables_payment_batches WHERE id = checked_id;

  SELECT count(*)::integer, COALESCE(sum(amount), 0),
         COALESCE(sum(functional_amount), 0),
         count(*) FILTER (WHERE status = 'accepted')::integer,
         count(*) FILTER (WHERE status = 'rejected')::integer
  INTO items_count, items_total, items_functional_total, accepted, rejected
  FROM finance_payables_payment_batch_items WHERE batch_id = checked_id;

  IF items_count <> batch.item_count
     OR items_total <> batch.total_amount
     OR items_functional_total <> batch.functional_total_amount THEN
    RAISE EXCEPTION 'payment batch % count or total differs from its items', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (batch.status = 'draft' AND EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status <> 'pending'))
     OR (batch.status = 'exported' AND EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status <> 'exported'))
     OR (batch.status = 'cancelled' AND EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status <> 'cancelled'))
     OR (batch.status = 'confirmed' AND EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status NOT IN ('accepted', 'rejected'))) THEN
    RAISE EXCEPTION 'payment batch % item statuses disagree with batch status %', checked_id, batch.status
      USING ERRCODE = 'check_violation';
  END IF;

  IF batch.status = 'confirmed' THEN
    IF accepted <> batch.accepted_count OR rejected <> batch.rejected_count THEN
      RAISE EXCEPTION 'payment batch % confirmation counts differ from its items', checked_id
        USING ERRCODE = 'check_violation';
    END IF;
    IF NOT EXISTS (
      SELECT 1 FROM finance_payables_payment_batch_confirmations c
      WHERE c.batch_id = checked_id
        AND c.format_key = batch.format_key
        AND c.accepted_count = accepted
        AND c.rejected_count = rejected
    ) THEN
      RAISE EXCEPTION 'payment batch % requires a matching confirmation import record', checked_id
        USING ERRCODE = 'check_violation';
    END IF;
  ELSIF EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_confirmations c WHERE c.batch_id = checked_id
  ) THEN
    RAISE EXCEPTION 'payment batch % has a confirmation record while status is %', checked_id, batch.status
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;

CREATE FUNCTION finance_payables_functional_residual(
  t bigint, c bigint, document bigint, day date, posting bigint, settlement bigint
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
