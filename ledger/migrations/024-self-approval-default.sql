-- finance-ledger-024-self-approval-default
-- Owner decision, 8 Dec 2026: a new book lets the preparer approve their own
-- Finance records. Absence of a duty-separation row used to mean a second
-- person must approve. Record that previous meaning for every company that
-- already has a book and no duty-separation row, then treat absence as
-- self-approval allowed. Companies that already saved a row are not rewritten.

CREATE OR REPLACE FUNCTION finance_ledger_record_duty_separation_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  current boolean;
BEGIN
  SELECT required INTO current FROM finance_ledger_duty_separation_changes
    WHERE company_id = NEW.company_id ORDER BY change_number DESC LIMIT 1;
  IF COALESCE(current, false) = NEW.required THEN
    RAISE EXCEPTION 'duty separation of company % is already %', NEW.company_id,
      CASE WHEN NEW.required THEN 'required' ELSE 'not required' END USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.change_number := COALESCE((SELECT max(change_number) FROM finance_ledger_duty_separation_changes WHERE company_id = NEW.company_id), 0) + 1;
  NEW.changed_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;

INSERT INTO finance_ledger_duty_separation_changes(
  tenant_id, company_id, change_number, required, reason,
  changed_by_user_id, changed_by_impersonator_id, changed_at)
SELECT b.tenant_id, b.company_id, NULL, true, NULL,
  c.changed_by_user_id, c.changed_by_impersonator_id, NULL
FROM finance_ledger_books b
JOIN LATERAL (
  SELECT changed_by_user_id, changed_by_impersonator_id
  FROM finance_ledger_bookkeeping_changes
  WHERE company_id = b.company_id
  ORDER BY change_number DESC
  LIMIT 1
) c ON true
WHERE NOT EXISTS (
  SELECT 1 FROM finance_ledger_duty_separation_changes d
  WHERE d.company_id = b.company_id
);
