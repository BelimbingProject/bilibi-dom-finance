-- The SST reversed when a customer takes an early-payment cash discount, one
-- row per tax code and tariff code of the discounted invoice, kept for the SST
-- return to route to the box of the original invoice, and in the receipt's
-- currency too for the fiscal note. A receipt records `reversal`
-- rows (the tax its invoice charged is taken back); reversing the receipt
-- records `restoration` rows in the reversal's period. Each row is a positive
-- magnitude with its direction; the SST return gives a reversal its negative
-- sign and a restoration its positive one.
--
-- Ledger account and tax code identifiers are the owners' data: the account
-- has no foreign key, the tax code is kept as its document tax line names it.

CREATE TABLE finance_receivables_cash_discount_tax_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  payment_id bigint NOT NULL,
  document_id bigint NOT NULL,
  tax_code_id bigint NOT NULL,
  tax_code varchar(50) NOT NULL,
  tax_rate numeric(9, 4) NOT NULL,
  account_id bigint NOT NULL,
  tariff_code varchar(32) NOT NULL DEFAULT '',
  txn_taxable_amount numeric(20, 4) NOT NULL,
  txn_tax_amount numeric(20, 4) NOT NULL,
  direction varchar(16) NOT NULL,
  taxable_amount numeric(20, 4) NOT NULL,
  tax_amount numeric(20, 4) NOT NULL,
  entry_date date NOT NULL,
  ledger_entry_number bigint NOT NULL,
  recorded_at timestamp(6) NOT NULL DEFAULT (now() AT TIME ZONE 'UTC'),
  CONSTRAINT finance_receivables_cash_discount_tax_lines_payment_fkey
    FOREIGN KEY (payment_id, company_id)
    REFERENCES finance_receivables_payments (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_receivables_cash_discount_tax_lines_document_fkey
    FOREIGN KEY (document_id, company_id)
    REFERENCES finance_receivables_documents (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_receivables_cash_discount_tax_lines_direction
    CHECK (direction IN ('reversal', 'restoration')),
  CONSTRAINT finance_receivables_cash_discount_tax_lines_amounts
    CHECK (taxable_amount >= 0 AND tax_amount >= 0 AND (taxable_amount > 0 OR tax_amount > 0)),
  CONSTRAINT finance_receivables_cash_discount_tax_lines_entry
    CHECK (ledger_entry_number > 0)
);

CREATE INDEX finance_receivables_cash_discount_tax_lines_company_date_index
  ON finance_receivables_cash_discount_tax_lines (tenant_id, company_id, entry_date, ledger_entry_number);
CREATE INDEX finance_receivables_cash_discount_tax_lines_payment_index
  ON finance_receivables_cash_discount_tax_lines (payment_id);

CREATE TRIGGER finance_receivables_cash_discount_tax_lines_kept
  BEFORE UPDATE OR DELETE ON finance_receivables_cash_discount_tax_lines
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();
CREATE TRIGGER finance_receivables_cash_discount_tax_lines_no_truncate
  BEFORE TRUNCATE ON finance_receivables_cash_discount_tax_lines
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();
