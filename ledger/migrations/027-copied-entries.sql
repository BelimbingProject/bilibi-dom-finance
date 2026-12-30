-- An entry brought in from another system is not a late recording.
-- Existing rows stay false: a hand-entered entry is never marked copied.
-- ADD COLUMN ... NOT NULL DEFAULT false does not rewrite rows, so the
-- append-only trigger on this table does not run.
ALTER TABLE finance_ledger_entries
  ADD COLUMN copied boolean NOT NULL DEFAULT false;

CREATE OR REPLACE FUNCTION finance_ledger_record_late_recording_review() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  entry finance_ledger_entries%ROWTYPE;
BEGIN
  SELECT * INTO entry FROM finance_ledger_entries WHERE id = NEW.entry_id;
  IF entry.copied THEN
    RAISE EXCEPTION 'journal entry % was copied from another system', NEW.entry_id USING ERRCODE = 'restrict_violation';
  END IF;
  IF CAST(entry.posted_at AS date) - entry.entry_date < 45 THEN
    RAISE EXCEPTION 'journal entry % was not recorded late', NEW.entry_id USING ERRCODE = 'restrict_violation';
  END IF;
  IF NEW.reviewed_by_user_id IN (entry.posted_by_user_id, entry.posted_by_impersonator_id)
    OR NEW.reviewed_by_impersonator_id IN (entry.posted_by_user_id, entry.posted_by_impersonator_id) THEN
    RAISE EXCEPTION 'journal entry % was posted by the reviewer', NEW.entry_id USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.reviewed_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;
