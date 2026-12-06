-- Supplier bank details & national ID, paying company bank account details
-- per ledger account, and incremental/partial payment batch confirmations.

ALTER TABLE finance_payables_vendors
  ADD COLUMN bank_account_number varchar(64),
  ADD COLUMN bank_code varchar(32),
  ADD COLUMN payee_id varchar(64),
  ADD COLUMN national_id varchar(64),
  ADD CONSTRAINT finance_payables_vendors_bank_account_number_nonblank
    CHECK (bank_account_number IS NULL OR btrim(bank_account_number) <> ''),
  ADD CONSTRAINT finance_payables_vendors_bank_code_nonblank
    CHECK (bank_code IS NULL OR btrim(bank_code) <> ''),
  ADD CONSTRAINT finance_payables_vendors_payee_id_nonblank
    CHECK (payee_id IS NULL OR btrim(payee_id) <> ''),
  ADD CONSTRAINT finance_payables_vendors_national_id_nonblank
    CHECK (national_id IS NULL OR btrim(national_id) <> '');

CREATE TABLE finance_payables_bank_accounts (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  ledger_account_id bigint NOT NULL,
  bank_account_number varchar(64),
  bank_code varchar(32),
  payer_id varchar(64),
  inserted_at timestamp(6) NOT NULL,
  updated_at timestamp(6) NOT NULL,
  UNIQUE (tenant_id, company_id, id),
  UNIQUE (tenant_id, company_id, ledger_account_id),
  FOREIGN KEY (company_id) REFERENCES finance_ledger_books (company_id),
  FOREIGN KEY (ledger_account_id, company_id) REFERENCES finance_ledger_accounts (id, company_id),
  CONSTRAINT finance_payables_bank_accounts_number_nonblank
    CHECK (bank_account_number IS NULL OR btrim(bank_account_number) <> ''),
  CONSTRAINT finance_payables_bank_accounts_code_nonblank
    CHECK (bank_code IS NULL OR btrim(bank_code) <> ''),
  CONSTRAINT finance_payables_bank_accounts_payer_id_nonblank
    CHECK (payer_id IS NULL OR btrim(payer_id) <> '')
);

CREATE INDEX finance_payables_bank_accounts_tenant_company_index
  ON finance_payables_bank_accounts (tenant_id, company_id);

CREATE TRIGGER finance_payables_bank_accounts_kept
  BEFORE DELETE ON finance_payables_bank_accounts
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_bank_accounts_no_truncate
  BEFORE TRUNCATE ON finance_payables_bank_accounts
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

-- Allow multiple confirmation return files per batch when a bank reports
-- only the accepted or rejected subset; unmentioned items stay exported.
DROP INDEX finance_payables_payment_batch_confirmations_batch_unique;

CREATE INDEX finance_payables_payment_batch_confirmations_batch_index
  ON finance_payables_payment_batch_confirmations (batch_id, id);

ALTER TABLE finance_payables_payment_batches
  DROP CONSTRAINT finance_payables_payment_batches_confirmed_fields,
  ADD CONSTRAINT finance_payables_payment_batches_confirmed_fields
    CHECK ((status = 'confirmed') = (confirmed_by_user_id IS NOT NULL AND confirmed_at IS NOT NULL)),
  ADD CONSTRAINT finance_payables_payment_batches_confirmation_counts_scope
    CHECK (
      (status IN ('exported', 'confirmed') AND (accepted_count IS NULL) = (rejected_count IS NULL))
      OR (status NOT IN ('exported', 'confirmed') AND accepted_count IS NULL AND rejected_count IS NULL)
    );

CREATE OR REPLACE FUNCTION finance_payables_payment_batch_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  stamp timestamptz := clock_timestamp();
BEGIN
  IF NOT ((OLD.status = 'draft' AND NEW.status IN ('exported', 'cancelled'))
          OR (OLD.status = 'exported' AND NEW.status IN ('exported', 'confirmed', 'cancelled'))) THEN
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
  conf_rows integer;
  conf_accepted integer;
  conf_rejected integer;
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
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status NOT IN ('exported', 'accepted', 'rejected')))
     OR (batch.status = 'cancelled' AND EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status <> 'cancelled'))
     OR (batch.status = 'confirmed' AND EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_items WHERE batch_id = checked_id AND status NOT IN ('accepted', 'rejected'))) THEN
    RAISE EXCEPTION 'payment batch % item statuses disagree with batch status %', checked_id, batch.status
      USING ERRCODE = 'check_violation';
  END IF;

  SELECT count(*)::integer, COALESCE(sum(accepted_count), 0)::integer, COALESCE(sum(rejected_count), 0)::integer
  INTO conf_rows, conf_accepted, conf_rejected
  FROM finance_payables_payment_batch_confirmations
  WHERE batch_id = checked_id AND format_key = batch.format_key;

  IF batch.status IN ('exported', 'confirmed') THEN
    IF batch.status = 'confirmed' THEN
      IF conf_rows = 0 OR accepted <> COALESCE(batch.accepted_count, -1) OR rejected <> COALESCE(batch.rejected_count, -1)
         OR conf_accepted <> accepted OR conf_rejected <> rejected THEN
        RAISE EXCEPTION 'payment batch % confirmation counts differ from its items', checked_id
          USING ERRCODE = 'check_violation';
      END IF;
    ELSE
      IF conf_rows = 0 THEN
        IF accepted <> 0 OR rejected <> 0 OR batch.accepted_count IS NOT NULL OR batch.rejected_count IS NOT NULL THEN
          RAISE EXCEPTION 'payment batch % unconfirmed export cannot have confirmed item counts', checked_id
            USING ERRCODE = 'check_violation';
        END IF;
      ELSE
        IF accepted <> COALESCE(batch.accepted_count, -1) OR rejected <> COALESCE(batch.rejected_count, -1)
           OR conf_accepted <> accepted OR conf_rejected <> rejected
           OR accepted + rejected >= batch.item_count THEN
          RAISE EXCEPTION 'payment batch % partial confirmation counts disagree with its items', checked_id
            USING ERRCODE = 'check_violation';
        END IF;
      END IF;
    END IF;
  ELSIF EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_confirmations c WHERE c.batch_id = checked_id
  ) THEN
    RAISE EXCEPTION 'payment batch % has a confirmation record while status is %', checked_id, batch.status
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_confirmations c
    WHERE c.batch_id = checked_id AND c.format_key <> batch.format_key
  ) THEN
    RAISE EXCEPTION 'payment batch % confirmation format disagrees with batch format', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;
