-- Company-scoped early-payment cash-discount terms and immutable settlement
-- discount fields on receipts and allocations. Ledger account IDs deliberately
-- have no foreign keys; the owning facade validates them on the company chart.

CREATE TABLE finance_receivables_cash_discount_terms (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  code varchar(50) NOT NULL,
  name varchar(200) NOT NULL,
  discount_days integer NOT NULL,
  rate numeric(9, 4) NOT NULL,
  account_id bigint,
  active boolean NOT NULL DEFAULT true,
  inserted_at timestamp(0) NOT NULL,
  updated_at timestamp(0) NOT NULL,
  CONSTRAINT finance_receivables_cash_discount_terms_days
    CHECK (discount_days BETWEEN 0 AND 3650),
  CONSTRAINT finance_receivables_cash_discount_terms_rate
    CHECK (rate > 0 AND rate < 100)
);
CREATE UNIQUE INDEX finance_receivables_cash_discount_terms_id_company_unique
  ON finance_receivables_cash_discount_terms (id, company_id);
CREATE UNIQUE INDEX finance_receivables_cash_discount_terms_company_code_unique
  ON finance_receivables_cash_discount_terms (company_id, code);
CREATE INDEX finance_receivables_cash_discount_terms_tenant_company_index
  ON finance_receivables_cash_discount_terms (tenant_id, company_id);

CREATE TRIGGER finance_receivables_cash_discount_terms_identity
  BEFORE UPDATE ON finance_receivables_cash_discount_terms
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_keep_identity(
    'tenant_id', 'company_id', 'code', 'discount_days', 'rate'
  );
CREATE TRIGGER finance_receivables_cash_discount_terms_kept
  BEFORE DELETE ON finance_receivables_cash_discount_terms
  FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();
CREATE TRIGGER finance_receivables_cash_discount_terms_no_truncate
  BEFORE TRUNCATE ON finance_receivables_cash_discount_terms
  FOR EACH STATEMENT EXECUTE FUNCTION finance_receivables_refuse_change();

ALTER TABLE finance_receivables_setups
  ADD COLUMN cash_discount_account_id bigint;
ALTER TABLE finance_receivables_setup_changes
  DROP CONSTRAINT finance_receivables_setup_changes_field,
  ADD CONSTRAINT finance_receivables_setup_changes_field
    CHECK (field IN ('receivable_account_id', 'income_account_id', 'cash_discount_account_id'));

ALTER TABLE finance_receivables_customers
  ADD COLUMN cash_discount_term_id bigint,
  ADD CONSTRAINT finance_receivables_customers_cash_discount_term_fkey
    FOREIGN KEY (cash_discount_term_id, company_id)
    REFERENCES finance_receivables_cash_discount_terms (id, company_id) ON DELETE RESTRICT;

ALTER TABLE finance_receivables_documents
  ADD COLUMN cash_discount_term_id bigint,
  ADD CONSTRAINT finance_receivables_documents_cash_discount_term_fkey
    FOREIGN KEY (cash_discount_term_id, company_id)
    REFERENCES finance_receivables_cash_discount_terms (id, company_id) ON DELETE RESTRICT,
  ADD CONSTRAINT finance_receivables_documents_cash_discount_kind
    CHECK (cash_discount_term_id IS NULL OR kind = 'invoice');

ALTER TABLE finance_receivables_payments
  ADD COLUMN discount_total numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_receivables_payments_discount_total
    CHECK (discount_total >= 0);

ALTER TABLE finance_receivables_allocations
  ADD COLUMN settled_amount numeric(20, 4) NOT NULL,
  ADD COLUMN cash_received numeric(20, 4) NOT NULL,
  ADD COLUMN discount_amount numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN cash_discount_term_id bigint,
  ADD COLUMN discount_account_id bigint,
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

CREATE OR REPLACE FUNCTION finance_receivables_check_payment() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
BEGIN
  IF TG_TABLE_NAME = 'finance_receivables_payments' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.payment_id;
  END IF;

  IF (SELECT p.amount - COALESCE(sum(a.cash_received), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.amount) <> 0 THEN
    RAISE EXCEPTION 'payment % cash allocations do not equal its amount', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT p.discount_total - COALESCE(sum(a.discount_amount), 0)
      FROM finance_receivables_payments p
      LEFT JOIN finance_receivables_allocations a ON a.payment_id = p.id
      WHERE p.id = checked_id GROUP BY p.discount_total) <> 0 THEN
    RAISE EXCEPTION 'payment % discount allocations do not equal its discount_total', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_receivables_allocations a
    WHERE a.payment_id = checked_id
      AND finance_receivables_outstanding(a.document_id) < 0
  ) THEN
    RAISE EXCEPTION 'payment % settles an invoice beyond what it owes', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;
