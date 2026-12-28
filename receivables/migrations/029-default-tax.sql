-- No existing customer or company has chosen a usual tax code.
ALTER TABLE finance_receivables_setups
  ADD COLUMN default_tax_code_id bigint,
  ADD FOREIGN KEY (default_tax_code_id, company_id)
    REFERENCES finance_receivables_tax_codes (id, company_id) ON DELETE RESTRICT;

ALTER TABLE finance_receivables_customers
  ADD COLUMN default_tax_code_id bigint,
  ADD FOREIGN KEY (default_tax_code_id, company_id)
    REFERENCES finance_receivables_tax_codes (id, company_id) ON DELETE RESTRICT;
