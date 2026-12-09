-- Budget books: one company's plan for one fiscal year, a line per ledger
-- account with its annual amount and monthly phasing. Unlike issued reports,
-- a budget is current data a person keeps changing, so its rows are updated
-- in place and the mutation audit keeps the history.

CREATE TABLE finance_reports_budget_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  fiscal_year_id bigint NOT NULL,
  fiscal_year_start date NOT NULL,
  fiscal_year_end date NOT NULL,
  account_id bigint NOT NULL,
  annual_amount numeric(20,4) NOT NULL,
  -- One decimal string per fiscal month, in the book's minor units, adding up
  -- to annual_amount.
  phases jsonb NOT NULL,
  updated_by_user_id bigint NOT NULL,
  updated_by_impersonator_id bigint,
  updated_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (tenant_id, company_id, fiscal_year_id, account_id),
  CHECK (fiscal_year_start <= fiscal_year_end)
);
CREATE INDEX finance_reports_budget_lines_scope
  ON finance_reports_budget_lines (tenant_id, company_id, fiscal_year_id, account_id);
