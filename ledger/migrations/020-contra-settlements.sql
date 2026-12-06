-- Contra settlements: offsetting an open customer invoice against an open
-- supplier bill for the same Core party in one audited ledger posting.

CREATE TABLE finance_ledger_contras (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  contra_number bigint NOT NULL CHECK (contra_number > 0),
  contra_reference varchar(64) NOT NULL CHECK (length(btrim(contra_reference)) > 0),
  contra_date date NOT NULL,
  party_kind varchar(16) NOT NULL CHECK (party_kind IN ('company', 'person')),
  party_id bigint NOT NULL CHECK (party_id > 0),
  party_code text NOT NULL DEFAULT '',
  party_name text NOT NULL DEFAULT '',
  customer_id bigint NOT NULL CHECK (customer_id > 0),
  vendor_id bigint NOT NULL CHECK (vendor_id > 0),
  receivable_document_id bigint NOT NULL CHECK (receivable_document_id > 0),
  receivable_document_reference varchar(128) NOT NULL CHECK (length(btrim(receivable_document_reference)) > 0),
  payable_document_id bigint NOT NULL CHECK (payable_document_id > 0),
  payable_document_reference varchar(128) NOT NULL CHECK (length(btrim(payable_document_reference)) > 0),
  receivable_account_id bigint NOT NULL,
  payable_account_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  currency_minor_units smallint NOT NULL CHECK (currency_minor_units BETWEEN 0 AND 4),
  functional_currency_code varchar(3) NOT NULL CHECK (functional_currency_code ~ '^[A-Z]{3}$'),
  amount numeric(20, 4) NOT NULL CHECK (amount > 0),
  functional_receivable_amount numeric(20, 4) NOT NULL CHECK (functional_receivable_amount > 0),
  functional_payable_amount numeric(20, 4) NOT NULL CHECK (functional_payable_amount > 0),
  realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0,
  reference varchar(100),
  description varchar(500),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CHECK (ledger_entry_number > 0),
  recorded_by_user_id bigint NOT NULL,
  recorded_by_impersonator_id bigint,
  recorded_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (company_id, contra_number),
  UNIQUE (company_id, contra_reference),
  UNIQUE (id, company_id),
  UNIQUE (company_id, ledger_entry_id),
  FOREIGN KEY (ledger_entry_id, company_id) REFERENCES finance_ledger_entries(id, company_id),
  FOREIGN KEY (receivable_account_id, company_id) REFERENCES finance_ledger_accounts(id, company_id),
  FOREIGN KEY (payable_account_id, company_id) REFERENCES finance_ledger_accounts(id, company_id),
  CHECK (functional_payable_amount - functional_receivable_amount = realized_fx_gain_loss),
  CHECK (
    currency_code <> functional_currency_code
    OR (
      functional_receivable_amount = amount
      AND functional_payable_amount = amount
      AND realized_fx_gain_loss = 0
    )
  )
);

CREATE INDEX finance_ledger_contras_company_party
  ON finance_ledger_contras (tenant_id, company_id, party_kind, party_id, contra_date, id);

CREATE INDEX finance_ledger_contras_company_date
  ON finance_ledger_contras (tenant_id, company_id, contra_date, id);

CREATE TRIGGER finance_ledger_contras_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_contras
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TRIGGER finance_ledger_contras_no_truncate
  BEFORE TRUNCATE ON finance_ledger_contras
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE FUNCTION finance_ledger_guard_contra_number() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM id FROM companies WHERE tenant_id = NEW.tenant_id AND id = NEW.company_id FOR NO KEY UPDATE;
  IF NEW.contra_number IS DISTINCT FROM COALESCE(
    (SELECT max(contra_number) FROM finance_ledger_contras
     WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id), 0) + 1 THEN
    RAISE EXCEPTION 'contra % is not the next number for company %',
      NEW.contra_number, NEW.company_id
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_contras_number
  BEFORE INSERT ON finance_ledger_contras
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_guard_contra_number();

CREATE TABLE finance_ledger_contra_reversals (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  contra_id bigint NOT NULL,
  reversal_date date NOT NULL,
  reason varchar(500) NOT NULL CHECK (length(btrim(reason)) > 0),
  ledger_entry_id bigint NOT NULL,
  ledger_entry_number bigint NOT NULL CHECK (ledger_entry_number > 0),
  reversed_by_user_id bigint NOT NULL,
  reversed_by_impersonator_id bigint,
  reversed_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (contra_id),
  UNIQUE (company_id, ledger_entry_id),
  FOREIGN KEY (contra_id, company_id) REFERENCES finance_ledger_contras(id, company_id),
  FOREIGN KEY (ledger_entry_id, company_id) REFERENCES finance_ledger_entries(id, company_id)
);

CREATE TRIGGER finance_ledger_contra_reversals_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_contra_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TRIGGER finance_ledger_contra_reversals_no_truncate
  BEFORE TRUNCATE ON finance_ledger_contra_reversals
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE FUNCTION finance_ledger_guard_contra_reversal() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  contra finance_ledger_contras%ROWTYPE;
BEGIN
  SELECT * INTO STRICT contra FROM finance_ledger_contras
  WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND id = NEW.contra_id;

  IF NEW.reversal_date < contra.contra_date THEN
    RAISE EXCEPTION 'contra reversal % cannot precede contra date', NEW.contra_id
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_contra_reversals_guard
  BEFORE INSERT ON finance_ledger_contra_reversals
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_guard_contra_reversal();
