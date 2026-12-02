-- Every discounted allocation must reference its early-payment cash-discount
-- term as well as its discount ledger account.
ALTER TABLE finance_receivables_allocations
  DROP CONSTRAINT finance_receivables_allocations_discount_amounts,
  ADD CONSTRAINT finance_receivables_allocations_discount_amounts
    CHECK (
      settled_amount = amount
      AND settled_amount > 0
      AND cash_received > 0
      AND discount_amount >= 0
      AND cash_received + discount_amount = settled_amount
      AND (discount_amount = 0 OR (cash_discount_term_id IS NOT NULL AND discount_account_id IS NOT NULL))
      AND (discount_amount > 0 OR (cash_discount_term_id IS NULL AND discount_account_id IS NULL))
    );
