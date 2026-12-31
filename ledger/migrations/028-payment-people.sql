-- How many people a payment takes where separation of duties is required: 2,
-- so whoever recorded what it pays cannot release it, or 3, so neither can
-- whoever approved it. Existing settings keep two.
ALTER TABLE finance_ledger_duty_separation_changes
  ADD COLUMN people smallint NOT NULL DEFAULT 2
  CONSTRAINT finance_ledger_duty_separation_changes_people CHECK (people IN (2, 3));

CREATE OR REPLACE FUNCTION finance_ledger_record_duty_separation_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  latest finance_ledger_duty_separation_changes%ROWTYPE;
BEGIN
  SELECT * INTO latest FROM finance_ledger_duty_separation_changes
    WHERE company_id = NEW.company_id ORDER BY change_number DESC LIMIT 1;
  IF COALESCE(latest.required, true) = NEW.required AND COALESCE(latest.people, 2) = NEW.people THEN
    RAISE EXCEPTION 'duty separation of company % is already %', NEW.company_id,
      CASE WHEN NEW.required THEN 'required' ELSE 'not required' END USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.change_number := COALESCE((SELECT max(change_number) FROM finance_ledger_duty_separation_changes WHERE company_id = NEW.company_id), 0) + 1;
  NEW.changed_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;
