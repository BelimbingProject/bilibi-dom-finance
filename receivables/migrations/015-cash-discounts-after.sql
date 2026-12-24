-- Puts back the allocations 015-cash-discounts-before.sql kept, with the
-- columns and checks 015 gave the stand-in. No receipt before 015 took a
-- discount: the cash received settled the whole amount.
DO $$
BEGIN
  IF to_regclass('finance_receivables_allocations_kept') IS NULL THEN
    RETURN;
  END IF;
  DROP TABLE finance_receivables_allocations;
  ALTER TABLE finance_receivables_allocations_kept RENAME TO finance_receivables_allocations;
  ALTER TABLE finance_receivables_allocations DISABLE TRIGGER USER;
  ALTER TABLE finance_receivables_allocations
    ADD COLUMN settled_amount numeric(20, 4),
    ADD COLUMN cash_received numeric(20, 4),
    ADD COLUMN discount_amount numeric(20, 4) NOT NULL DEFAULT 0,
    ADD COLUMN cash_discount_term_id bigint,
    ADD COLUMN discount_account_id bigint;
  UPDATE finance_receivables_allocations SET settled_amount = amount, cash_received = amount;
  ALTER TABLE finance_receivables_allocations
    ALTER COLUMN settled_amount SET NOT NULL,
    ALTER COLUMN cash_received SET NOT NULL,
    ADD CONSTRAINT finance_receivables_allocations_cash_discount_term_fkey
      FOREIGN KEY (cash_discount_term_id, company_id)
      REFERENCES finance_receivables_cash_discount_terms (id, company_id) ON DELETE RESTRICT,
    ADD CONSTRAINT finance_receivables_allocations_discount_amounts
      CHECK (
        settled_amount = amount
        AND settled_amount > 0
        AND cash_received > 0
        AND discount_amount >= 0
        AND cash_received + discount_amount = settled_amount
        AND (discount_amount = 0 OR discount_account_id IS NOT NULL)
        AND (discount_amount > 0 OR (cash_discount_term_id IS NULL AND discount_account_id IS NULL))
      );
  ALTER TABLE finance_receivables_allocations ENABLE TRIGGER USER;
END $$;
