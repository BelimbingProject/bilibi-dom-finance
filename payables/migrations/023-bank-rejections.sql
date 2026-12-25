-- A person can record that the bank rejected one payment without its return
-- file. The outcome is one more row of the batch's append-only bank outcomes,
-- naming the item instead of a file, so every count check still holds.
-- Undoing it removes that row and puts the item back to waiting for the bank;
-- the audit history keeps both. A bank file's row is never removed.
ALTER TABLE finance_payables_payment_batch_confirmations
  ADD COLUMN rejected_item_id bigint,
  ALTER COLUMN file_name DROP NOT NULL,
  ALTER COLUMN content_type DROP NOT NULL,
  ALTER COLUMN byte_size DROP NOT NULL,
  ALTER COLUMN sha256 DROP NOT NULL,
  ADD CONSTRAINT finance_payables_payment_batch_confirmations_item_fkey
    FOREIGN KEY (rejected_item_id, company_id)
    REFERENCES finance_payables_payment_batch_items (id, company_id) ON DELETE RESTRICT,
  ADD CONSTRAINT finance_payables_payment_batch_confirmations_file_or_item
    CHECK (
      CASE WHEN rejected_item_id IS NULL
        THEN num_nonnulls(file_name, content_type, byte_size, sha256) = 4
        ELSE num_nonnulls(artifact_id, file_name, content_type, byte_size, sha256) = 0
             AND accepted_count = 0 AND rejected_count = 1
      END
    );

CREATE UNIQUE INDEX finance_payables_payment_batch_confirmations_item_unique
  ON finance_payables_payment_batch_confirmations (rejected_item_id)
  WHERE rejected_item_id IS NOT NULL;

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_confirmation_recorded() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.rejected_item_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_items i
    WHERE i.id = NEW.rejected_item_id AND i.batch_id = NEW.batch_id
      AND i.tenant_id = NEW.tenant_id AND i.company_id = NEW.company_id
      AND i.status = 'exported'
  ) THEN
    RAISE EXCEPTION 'payment batch item % is not waiting for the bank', NEW.rejected_item_id
      USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.imported_at := clock_timestamp();
  RETURN NEW;
END
$$;

DROP TRIGGER finance_payables_payment_batch_confirmations_append_only
  ON finance_payables_payment_batch_confirmations;

CREATE TRIGGER finance_payables_payment_batch_confirmations_append_only
  BEFORE UPDATE ON finance_payables_payment_batch_confirmations
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE FUNCTION finance_payables_payment_batch_confirmation_removed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.rejected_item_id IS NULL OR NOT EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_items i
    WHERE i.id = OLD.rejected_item_id AND i.status = 'exported'
  ) THEN
    RAISE EXCEPTION 'finance payables keeps % rows: DELETE is refused', TG_TABLE_NAME
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN OLD;
END
$$;

CREATE TRIGGER finance_payables_payment_batch_confirmations_kept
  BEFORE DELETE ON finance_payables_payment_batch_confirmations
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_batch_confirmation_removed();

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  stamp timestamptz := clock_timestamp();
BEGIN
  IF NOT ((OLD.status = 'draft' AND NEW.status IN ('exported', 'cancelled'))
          OR (OLD.status = 'exported' AND NEW.status IN ('exported', 'confirmed', 'cancelled'))
          OR (OLD.status = 'confirmed' AND NEW.status = 'exported')) THEN
    RAISE EXCEPTION 'payment batch % cannot move from % to %',
      OLD.id, OLD.status, NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF OLD.status = 'exported' AND NEW.status = 'cancelled' AND EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_confirmations c WHERE c.batch_id = OLD.id
  ) THEN
    RAISE EXCEPTION 'payment batch % already has confirmed items and cannot be cancelled',
      OLD.id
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

  IF OLD.status = 'draft' AND NEW.status = 'exported' THEN
    NEW.exported_at := stamp;
  ELSIF NEW.status = 'confirmed' THEN
    NEW.confirmed_at := stamp;
  ELSIF NEW.status = 'cancelled' THEN
    NEW.cancelled_at := stamp;
  ELSIF OLD.status = 'confirmed' THEN
    NEW.confirmed_at := NULL;
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_item_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT ((OLD.status = 'pending' AND NEW.status IN ('exported', 'cancelled'))
          OR (OLD.status = 'exported' AND NEW.status IN ('accepted', 'rejected', 'cancelled'))
          OR (OLD.status = 'rejected' AND NEW.status = 'exported'
              AND EXISTS (
                SELECT 1 FROM finance_payables_payment_batch_confirmations c
                WHERE c.rejected_item_id = OLD.id)
              AND NOT EXISTS (
                SELECT 1 FROM finance_payables_payments r
                WHERE r.tenant_id = OLD.tenant_id AND r.company_id = OLD.company_id
                  AND r.reverses_payment_id = OLD.payment_id))) THEN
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
  ELSIF OLD.status = 'rejected' THEN
    NEW.confirmed_at := NULL;
  ELSE
    NEW.confirmed_at := OLD.confirmed_at;
  END IF;

  RETURN NEW;
END
$$;
