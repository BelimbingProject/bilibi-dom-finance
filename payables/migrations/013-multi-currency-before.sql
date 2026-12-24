-- 013 adds required columns to most Payables tables, so it cannot run on
-- records already there. It is applied on live databases and never changes, so
-- an empty table of the same shape stands in for each filled one while it
-- runs, and 013-multi-currency-after.sql gives the kept rows their columns.
-- Nothing happens where 013 has run or a table is empty.
DO $$
DECLARE
  records text;
  filled boolean;
BEGIN
  IF EXISTS (
    SELECT 1 FROM pg_attribute
    WHERE attrelid = 'finance_payables_documents'::regclass AND attname = 'book_currency_code'
  ) THEN
    RETURN;
  END IF;
  FOREACH records IN ARRAY ARRAY[
    'finance_payables_documents',
    'finance_payables_document_lines',
    'finance_payables_document_tax_lines',
    'finance_payables_payment_requests',
    'finance_payables_payments',
    'finance_payables_payment_allocations',
    'finance_payables_opening_items',
    'finance_payables_settlements',
    'finance_payables_payment_batches',
    'finance_payables_payment_batch_items'
  ] LOOP
    EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I)', records) INTO filled;
    IF filled THEN
      EXECUTE format('ALTER TABLE %I RENAME TO %I', records, records || '_kept');
      EXECUTE format('CREATE TABLE %I (LIKE %I INCLUDING ALL)', records, records || '_kept');
    END IF;
  END LOOP;
END $$;
