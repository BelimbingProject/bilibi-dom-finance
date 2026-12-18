-- Composite indexes supporting sorted views on /finance/payables/bills.

CREATE INDEX finance_payables_documents_due_date_idx
  ON finance_payables_documents (tenant_id, company_id, due_date, id);

CREATE INDEX finance_payables_documents_party_name_idx
  ON finance_payables_documents (tenant_id, company_id, lower(party_name), id);

CREATE INDEX finance_payables_documents_functional_total_idx
  ON finance_payables_documents (tenant_id, company_id, functional_total, id);

CREATE INDEX finance_payables_documents_status_idx
  ON finance_payables_documents (tenant_id, company_id, status, id);
