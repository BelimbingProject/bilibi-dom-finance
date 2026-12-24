-- 017 adds required columns to documents, receipts, allocations, write-offs,
-- settlements and opening items, so it cannot run on records already there. It
-- is applied on live databases and never changes, so an empty table of the
-- same shape stands in for each filled one while it runs, and
-- 017-multi-currency-after.sql gives the kept rows their columns. Nothing
-- happens where 017 has run or a table is empty.
DO $$
DECLARE
  records text;
  filled boolean;
BEGIN
  IF EXISTS (
    SELECT 1 FROM pg_attribute
    WHERE attrelid = 'finance_receivables_documents'::regclass
      AND attname = 'functional_currency_code'
  ) THEN
    RETURN;
  END IF;
  FOREACH records IN ARRAY ARRAY[
    'finance_receivables_documents',
    'finance_receivables_payments',
    'finance_receivables_allocations',
    'finance_receivables_write_offs',
    'finance_receivables_write_off_events',
    'finance_receivables_settlements',
    'finance_receivables_opening_items'
  ] LOOP
    EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I)', records) INTO filled;
    IF filled THEN
      EXECUTE format('ALTER TABLE %I RENAME TO %I', records, records || '_kept');
      EXECUTE format('CREATE TABLE %I (LIKE %I INCLUDING ALL)', records, records || '_kept');
    END IF;
  END LOOP;
END $$;
