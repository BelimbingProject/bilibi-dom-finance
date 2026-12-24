-- 015 adds required columns to receipt allocations, so it cannot run once a
-- receipt has been recorded. It is applied on live databases and never
-- changes, so an empty table of the same shape stands in while it runs, and
-- 015-cash-discounts-after.sql gives the kept rows their columns. Nothing
-- happens where 015 has run or there are no allocations.
DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_attribute
    WHERE attrelid = 'finance_receivables_allocations'::regclass AND attname = 'settled_amount'
  ) AND EXISTS (SELECT 1 FROM finance_receivables_allocations) THEN
    ALTER TABLE finance_receivables_allocations RENAME TO finance_receivables_allocations_kept;
    CREATE TABLE finance_receivables_allocations
      (LIKE finance_receivables_allocations_kept INCLUDING ALL);
  END IF;
END $$;
