ALTER TABLE finance_payables_order_lines
  ADD COLUMN already_billed_quantity numeric(20, 4) NOT NULL DEFAULT 0
    CHECK (already_billed_quantity >= 0);
