-- 004 adds required columns to most reconciliation tables, so it cannot run on
-- records already there. It is applied on live databases and never changes, so
-- an empty table of the same shape stands in for each filled one while it
-- runs, and 004-multi-currency-after.sql gives the kept rows their columns.
-- Nothing happens where 004 has run or a table is empty.
DO $$
DECLARE
  records text;
  filled boolean;
BEGIN
  IF EXISTS (
    SELECT 1 FROM pg_attribute
    WHERE attrelid = 'finance_reconciliation_bank_accounts'::regclass
      AND attname = 'currency_code'
  ) THEN
    RETURN;
  END IF;
  FOREACH records IN ARRAY ARRAY[
    'finance_reconciliation_bank_accounts',
    'finance_reconciliation_statements',
    'finance_reconciliation_match_entries',
    'finance_reconciliation_reconciliations',
    'finance_reconciliation_reconciliation_events',
    'finance_reconciliation_opening_bridges',
    'finance_reconciliation_opening_items'
  ] LOOP
    EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I)', records) INTO filled;
    IF filled THEN
      EXECUTE format('ALTER TABLE %I RENAME TO %I', records, records || '_kept');
      EXECUTE format('CREATE TABLE %I (LIKE %I INCLUDING ALL)', records, records || '_kept');
    END IF;
  END LOOP;
END $$;
