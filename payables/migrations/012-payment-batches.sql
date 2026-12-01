-- Multi-supplier payment batch runs, active-batch membership uniqueness,
-- immutable confirmation records and payment reversal guards.

CREATE TABLE finance_payables_payment_batches (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  batch_number bigint NOT NULL,
  payment_date date NOT NULL,
  paid_from_account_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL,
  format_key varchar(64) NOT NULL,
  status varchar(24) NOT NULL,
  reference varchar(100),
  description varchar(500),
  item_count integer NOT NULL,
  total_amount numeric(20, 4) NOT NULL,
  export_artifact_id varchar(100),
  export_file_name varchar(255),
  export_content_type varchar(128),
  export_byte_size bigint,
  export_sha256 varchar(64),
  exported_by_user_id bigint,
  exported_by_impersonator_id bigint,
  exported_at timestamptz,
  confirmed_by_user_id bigint,
  confirmed_by_impersonator_id bigint,
  confirmed_at timestamptz,
  accepted_count integer,
  rejected_count integer,
  cancelled_by_user_id bigint,
  cancelled_by_impersonator_id bigint,
  cancelled_at timestamptz,
  cancel_reason varchar(500),
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL,
  CONSTRAINT finance_payables_payment_batches_number CHECK (batch_number > 0),
  CONSTRAINT finance_payables_payment_batches_currency_code CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT finance_payables_payment_batches_format_key CHECK (format_key ~ '^[a-z][a-z0-9_]*$'),
  CONSTRAINT finance_payables_payment_batches_status
    CHECK (status IN ('draft', 'exported', 'confirmed', 'cancelled')),
  CONSTRAINT finance_payables_payment_batches_item_count CHECK (item_count > 0),
  CONSTRAINT finance_payables_payment_batches_total_amount CHECK (total_amount > 0),
  CONSTRAINT finance_payables_payment_batches_paid_from_fkey
    FOREIGN KEY (paid_from_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_payables_payment_batches_export_complete
    CHECK (
      (export_artifact_id IS NULL
       AND export_file_name IS NULL
       AND export_content_type IS NULL
       AND export_byte_size IS NULL
       AND export_sha256 IS NULL
       AND exported_by_user_id IS NULL
       AND exported_by_impersonator_id IS NULL
       AND exported_at IS NULL)
      OR
      (export_artifact_id IS NOT NULL AND btrim(export_artifact_id) <> ''
       AND export_file_name IS NOT NULL AND btrim(export_file_name) <> ''
       AND export_content_type IS NOT NULL AND btrim(export_content_type) <> ''
       AND export_byte_size IS NOT NULL AND export_byte_size > 0
       AND export_sha256 IS NOT NULL AND export_sha256 ~ '^[0-9a-f]{64}$'
       AND exported_by_user_id IS NOT NULL
       AND exported_at IS NOT NULL)
    ),
  CONSTRAINT finance_payables_payment_batches_exported_requires_artifact
    CHECK (status NOT IN ('exported', 'confirmed') OR export_artifact_id IS NOT NULL),
  CONSTRAINT finance_payables_payment_batches_draft_unexported
    CHECK (status <> 'draft' OR export_artifact_id IS NULL),
  CONSTRAINT finance_payables_payment_batches_confirmed_fields
    CHECK (
      (status = 'confirmed') =
      (confirmed_by_user_id IS NOT NULL
       AND confirmed_at IS NOT NULL
       AND accepted_count IS NOT NULL
       AND rejected_count IS NOT NULL)
    ),
  CONSTRAINT finance_payables_payment_batches_confirmed_counts
    CHECK (
      status <> 'confirmed'
      OR (accepted_count >= 0 AND rejected_count >= 0 AND accepted_count + rejected_count = item_count)
    ),
  CONSTRAINT finance_payables_payment_batches_cancelled_fields
    CHECK (
      (status = 'cancelled') =
      (cancelled_by_user_id IS NOT NULL
       AND cancelled_at IS NOT NULL
       AND cancel_reason IS NOT NULL
       AND btrim(cancel_reason) <> '')
    )
);

CREATE UNIQUE INDEX finance_payables_payment_batches_id_company_unique
  ON finance_payables_payment_batches (id, company_id);

CREATE UNIQUE INDEX finance_payables_payment_batches_company_number_unique
  ON finance_payables_payment_batches (company_id, batch_number);

CREATE INDEX finance_payables_payment_batches_tenant_company_index
  ON finance_payables_payment_batches (tenant_id, company_id, batch_number DESC);

CREATE TABLE finance_payables_payment_batch_items (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  batch_id bigint NOT NULL,
  line_number integer NOT NULL,
  request_id bigint NOT NULL,
  payment_id bigint NOT NULL,
  party_key varchar(100) NOT NULL,
  party_code varchar(100) NOT NULL,
  party_name varchar(200) NOT NULL,
  amount numeric(20, 4) NOT NULL,
  currency_code varchar(3) NOT NULL,
  payment_reference varchar(100),
  status varchar(24) NOT NULL,
  bank_reference varchar(120),
  confirmation_detail varchar(500),
  confirmed_at timestamptz,
  CONSTRAINT finance_payables_payment_batch_items_batch_fkey
    FOREIGN KEY (batch_id, company_id)
    REFERENCES finance_payables_payment_batches (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_payables_payment_batch_items_request_fkey
    FOREIGN KEY (request_id, company_id)
    REFERENCES finance_payables_payment_requests (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_payables_payment_batch_items_payment_fkey
    FOREIGN KEY (payment_id, company_id)
    REFERENCES finance_payables_payments (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_payables_payment_batch_items_line_number CHECK (line_number > 0),
  CONSTRAINT finance_payables_payment_batch_items_amount CHECK (amount > 0),
  CONSTRAINT finance_payables_payment_batch_items_currency_code CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT finance_payables_payment_batch_items_status
    CHECK (status IN ('pending', 'exported', 'accepted', 'rejected', 'cancelled')),
  CONSTRAINT finance_payables_payment_batch_items_confirmed_at
    CHECK ((status IN ('accepted', 'rejected')) = (confirmed_at IS NOT NULL)),
  CONSTRAINT finance_payables_payment_batch_items_unconfirmed_clean
    CHECK (status IN ('accepted', 'rejected') OR (bank_reference IS NULL AND confirmation_detail IS NULL))
);

CREATE UNIQUE INDEX finance_payables_payment_batch_items_id_company_unique
  ON finance_payables_payment_batch_items (id, company_id);

CREATE UNIQUE INDEX finance_payables_payment_batch_items_batch_line_unique
  ON finance_payables_payment_batch_items (batch_id, line_number);

CREATE UNIQUE INDEX finance_payables_payment_batch_items_batch_payment_unique
  ON finance_payables_payment_batch_items (batch_id, payment_id);

CREATE UNIQUE INDEX finance_payables_payment_batch_items_batch_request_unique
  ON finance_payables_payment_batch_items (batch_id, request_id);

-- Prevent double-batching any payment or request across active/settled batches.
-- Cancelled batches and bank-rejected lines release their hold while preserving evidence.
CREATE UNIQUE INDEX finance_payables_payment_batch_items_active_payment_unique
  ON finance_payables_payment_batch_items (company_id, payment_id)
  WHERE status IN ('pending', 'exported', 'accepted');

CREATE UNIQUE INDEX finance_payables_payment_batch_items_active_request_unique
  ON finance_payables_payment_batch_items (company_id, request_id)
  WHERE status IN ('pending', 'exported', 'accepted');

CREATE INDEX finance_payables_payment_batch_items_tenant_company_index
  ON finance_payables_payment_batch_items (tenant_id, company_id, batch_id);

CREATE TABLE finance_payables_payment_batch_confirmations (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  batch_id bigint NOT NULL,
  format_key varchar(64) NOT NULL,
  artifact_id varchar(100),
  file_name varchar(255) NOT NULL,
  content_type varchar(128) NOT NULL,
  byte_size bigint NOT NULL,
  sha256 varchar(64) NOT NULL,
  accepted_count integer NOT NULL,
  rejected_count integer NOT NULL,
  imported_by_user_id bigint NOT NULL,
  imported_by_impersonator_id bigint,
  imported_at timestamptz NOT NULL,
  CONSTRAINT finance_payables_payment_batch_confirmations_batch_fkey
    FOREIGN KEY (batch_id, company_id)
    REFERENCES finance_payables_payment_batches (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_payables_payment_batch_confirmations_format_key
    CHECK (format_key ~ '^[a-z][a-z0-9_]*$'),
  CONSTRAINT finance_payables_payment_batch_confirmations_file_name
    CHECK (btrim(file_name) <> ''),
  CONSTRAINT finance_payables_payment_batch_confirmations_content_type
    CHECK (btrim(content_type) <> ''),
  CONSTRAINT finance_payables_payment_batch_confirmations_byte_size
    CHECK (byte_size > 0),
  CONSTRAINT finance_payables_payment_batch_confirmations_sha256
    CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  CONSTRAINT finance_payables_payment_batch_confirmations_counts
    CHECK (accepted_count >= 0 AND rejected_count >= 0 AND accepted_count + rejected_count > 0)
);

CREATE UNIQUE INDEX finance_payables_payment_batch_confirmations_batch_unique
  ON finance_payables_payment_batch_confirmations (batch_id);

CREATE INDEX finance_payables_payment_batch_confirmations_tenant_company_index
  ON finance_payables_payment_batch_confirmations (tenant_id, company_id);

CREATE FUNCTION finance_payables_payment_batch_recorded() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status <> 'draft' THEN
    RAISE EXCEPTION 'a payment batch is recorded as a draft'
      USING ERRCODE = 'restrict_violation';
  END IF;

  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR UPDATE;
  NEW.batch_number := COALESCE(
    (SELECT max(batch_number) FROM finance_payables_payment_batches
     WHERE company_id = NEW.company_id), 0) + 1;
  NEW.created_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE FUNCTION finance_payables_payment_batch_transition() RETURNS trigger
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
         NEW.created_by_user_id, NEW.created_by_impersonator_id, NEW.created_at)
       IS DISTINCT FROM
     ROW(OLD.tenant_id, OLD.company_id, OLD.batch_number, OLD.payment_date,
         OLD.paid_from_account_id, OLD.currency_code, OLD.format_key,
         OLD.reference, OLD.description, OLD.item_count, OLD.total_amount,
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

CREATE FUNCTION finance_payables_payment_batch_item_recorded() RETURNS trigger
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

  SELECT p.id, p.party_key, p.paid_from_account_id, p.amount, p.currency_code, p.reverses_payment_id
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
     OR payment.party_key <> NEW.party_key THEN
    RAISE EXCEPTION 'payment % facts differ from payment batch %',
      NEW.payment_id, NEW.batch_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE FUNCTION finance_payables_payment_batch_item_transition() RETURNS trigger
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
         NEW.party_name, NEW.amount, NEW.currency_code, NEW.payment_reference)
       IS DISTINCT FROM
     ROW(OLD.tenant_id, OLD.company_id, OLD.batch_id, OLD.line_number,
         OLD.request_id, OLD.payment_id, OLD.party_key, OLD.party_code,
         OLD.party_name, OLD.amount, OLD.currency_code, OLD.payment_reference) THEN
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

CREATE FUNCTION finance_payables_payment_batch_confirmation_recorded() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  NEW.imported_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE FUNCTION finance_payables_check_payment_batch() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  batch record;
  items_count integer;
  items_total numeric;
  accepted integer;
  rejected integer;
BEGIN
  IF TG_TABLE_NAME = 'finance_payables_payment_batches' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.batch_id;
  END IF;

  SELECT id, status, format_key, item_count, total_amount, accepted_count, rejected_count
  INTO batch
  FROM finance_payables_payment_batches WHERE id = checked_id;

  SELECT count(*)::integer, COALESCE(sum(amount), 0),
         count(*) FILTER (WHERE status = 'accepted')::integer,
         count(*) FILTER (WHERE status = 'rejected')::integer
  INTO items_count, items_total, accepted, rejected
  FROM finance_payables_payment_batch_items WHERE batch_id = checked_id;

  IF items_count <> batch.item_count OR items_total <> batch.total_amount THEN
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

CREATE FUNCTION finance_payables_refuse_batched_payment_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.reverses_payment_id IS NOT NULL AND EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_items i
    WHERE i.company_id = NEW.company_id
      AND i.payment_id = NEW.reverses_payment_id
      AND i.status IN ('pending', 'exported', 'accepted')
  ) THEN
    RAISE EXCEPTION 'payment % belongs to an active or bank-accepted payment batch and cannot be reversed',
      NEW.reverses_payment_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_payment_batches_recorded
  BEFORE INSERT ON finance_payables_payment_batches
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_batch_recorded();

CREATE TRIGGER finance_payables_payment_batches_transition
  BEFORE UPDATE ON finance_payables_payment_batches
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_batch_transition();

CREATE TRIGGER finance_payables_payment_batches_kept
  BEFORE DELETE ON finance_payables_payment_batches
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_payment_batches_no_truncate
  BEFORE TRUNCATE ON finance_payables_payment_batches
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_payment_batch_items_recorded
  BEFORE INSERT ON finance_payables_payment_batch_items
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_batch_item_recorded();

CREATE TRIGGER finance_payables_payment_batch_items_transition
  BEFORE UPDATE ON finance_payables_payment_batch_items
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_batch_item_transition();

CREATE TRIGGER finance_payables_payment_batch_items_kept
  BEFORE DELETE ON finance_payables_payment_batch_items
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_payment_batch_items_no_truncate
  BEFORE TRUNCATE ON finance_payables_payment_batch_items
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_payment_batch_confirmations_recorded
  BEFORE INSERT ON finance_payables_payment_batch_confirmations
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_batch_confirmation_recorded();

CREATE TRIGGER finance_payables_payment_batch_confirmations_append_only
  BEFORE UPDATE OR DELETE ON finance_payables_payment_batch_confirmations
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_payment_batch_confirmations_no_truncate
  BEFORE TRUNCATE ON finance_payables_payment_batch_confirmations
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE CONSTRAINT TRIGGER finance_payables_payment_batches_checked
  AFTER INSERT OR UPDATE ON finance_payables_payment_batches
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_payables_check_payment_batch();

CREATE CONSTRAINT TRIGGER finance_payables_payment_batch_items_checked
  AFTER INSERT OR UPDATE ON finance_payables_payment_batch_items
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_payables_check_payment_batch();

CREATE CONSTRAINT TRIGGER finance_payables_payment_batch_confirmations_checked
  AFTER INSERT ON finance_payables_payment_batch_confirmations
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_payables_check_payment_batch();

CREATE TRIGGER finance_payables_payments_refuse_batched_reversal
  BEFORE INSERT ON finance_payables_payments
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_batched_payment_reversal();
