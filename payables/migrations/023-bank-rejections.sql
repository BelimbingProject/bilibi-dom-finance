-- A person can record that the bank rejected one payment without its return
-- file. The outcome is one more row of the batch's append-only bank outcomes,
-- naming the item instead of a file, so every count check still holds.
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
