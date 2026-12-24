-- 017 adds required columns to both line tables, so it cannot run on lines
-- already recorded. It is applied on live databases and never changes, so an
-- empty table of the same shape stands in while it runs, and
-- 017-line-transaction-currency-after.sql gives the kept rows their columns.
-- Nothing happens where 017 has run or a table is empty.
DO $$
DECLARE
  lines text;
  filled boolean;
BEGIN
  FOREACH lines IN ARRAY ARRAY['finance_ledger_entry_lines', 'finance_ledger_journal_lines'] LOOP
    CONTINUE WHEN EXISTS (
      SELECT 1 FROM pg_attribute
      WHERE attrelid = lines::regclass AND attname = 'transaction_currency_code'
    );
    EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I)', lines) INTO filled;
    IF filled THEN
      EXECUTE format('ALTER TABLE %I RENAME TO %I', lines, lines || '_kept');
      EXECUTE format('CREATE TABLE %I (LIKE %I INCLUDING ALL)', lines, lines || '_kept');
    END IF;
  END LOOP;
END $$;
