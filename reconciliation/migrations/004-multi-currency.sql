-- finance/reconciliation 004: multi-currency bank accounts, statements,
-- matches, statement-line postings, reconciliations and opening bank bridges.
--
-- A bank account stores its own ISO 4217 currency_code alongside the company's
-- book_currency_code. Once a bank account has any statement, match,
-- reconciliation or opening bridge, its currency_code is fixed for good.
--
-- Statements, statement lines, matches, reconciliations and opening bridges
-- keep all amounts in the bank account's currency (matching transaction-currency
-- ledger lines) while retaining exchange_rate and functional-currency
-- equivalents on matched ledger entries, bank-created postings (charges and
-- interest), finalised reconciliations, and opening bank bridges/items.

ALTER TABLE finance_reconciliation_bank_accounts
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD CONSTRAINT finance_reconciliation_bank_accounts_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_reconciliation_bank_accounts_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$');

-- A bank account keeps its company, ledger account and book currency, and
-- keeps its currency_code once statements, matches, reconciliations or opening
-- bridges exist.
CREATE OR REPLACE FUNCTION finance_reconciliation_keep_identity() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.ledger_account_id <> OLD.ledger_account_id
    OR NEW.book_currency_code <> OLD.book_currency_code THEN
    RAISE EXCEPTION 'a bank account keeps its company, ledger account and book currency'
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.currency_code <> OLD.currency_code AND (
    EXISTS (SELECT 1 FROM finance_reconciliation_statements
            WHERE tenant_id = OLD.tenant_id AND company_id = OLD.company_id AND bank_account_id = OLD.id)
    OR EXISTS (SELECT 1 FROM finance_reconciliation_matches
               WHERE tenant_id = OLD.tenant_id AND company_id = OLD.company_id AND bank_account_id = OLD.id)
    OR EXISTS (SELECT 1 FROM finance_reconciliation_reconciliations
               WHERE tenant_id = OLD.tenant_id AND company_id = OLD.company_id AND bank_account_id = OLD.id)
    OR EXISTS (SELECT 1 FROM finance_reconciliation_opening_bridges
               WHERE tenant_id = OLD.tenant_id AND company_id = OLD.company_id AND bank_account_id = OLD.id)
  ) THEN
    RAISE EXCEPTION 'bank account % currency cannot change after activity exists', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

ALTER TABLE finance_reconciliation_statements
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD CONSTRAINT finance_reconciliation_statements_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$');

CREATE FUNCTION finance_reconciliation_check_statement_currency() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  acct_currency varchar(3);
BEGIN
  SELECT currency_code INTO acct_currency
  FROM finance_reconciliation_bank_accounts
  WHERE id = NEW.bank_account_id AND company_id = NEW.company_id;

  IF acct_currency IS NULL OR NEW.currency_code <> acct_currency THEN
    RAISE EXCEPTION 'statement currency % must match bank account % currency %',
      NEW.currency_code, NEW.bank_account_id, acct_currency
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_reconciliation_statements_currency
  BEFORE INSERT ON finance_reconciliation_statements
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_statement_currency();

ALTER TABLE finance_reconciliation_match_entries
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_reconciliation_match_entries_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_reconciliation_match_entries_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_reconciliation_match_entries_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  ADD CONSTRAINT finance_reconciliation_match_entries_functional
    CHECK (currency_code <> book_currency_code OR functional_amount = amount);

CREATE FUNCTION finance_reconciliation_check_match_entry_currency() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  acct record;
BEGIN
  SELECT currency_code, book_currency_code INTO acct
  FROM finance_reconciliation_bank_accounts
  WHERE id = NEW.bank_account_id AND company_id = NEW.company_id;

  IF acct IS NULL
     OR NEW.currency_code <> acct.currency_code
     OR NEW.book_currency_code <> acct.book_currency_code THEN
    RAISE EXCEPTION 'match entry currency %/% must match bank account % currency %/%',
      NEW.currency_code, NEW.book_currency_code, NEW.bank_account_id,
      acct.currency_code, acct.book_currency_code
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_reconciliation_match_entries_currency
  BEFORE INSERT ON finance_reconciliation_match_entries
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_match_entry_currency();

-- Append-only exchange-rate provenance for ledger entries posted directly from
-- unmatched statement lines (bank charges and interest).
CREATE TABLE finance_reconciliation_statement_line_postings (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  bank_account_id bigint NOT NULL,
  statement_line_id bigint NOT NULL,
  entry_id bigint NOT NULL,
  entry_number bigint NOT NULL,
  kind varchar(16) NOT NULL,
  currency_code varchar(3) NOT NULL,
  book_currency_code varchar(3) NOT NULL,
  exchange_rate numeric(30, 12) NOT NULL,
  transaction_amount numeric(20, 4) NOT NULL,
  functional_amount numeric(20, 4) NOT NULL,
  posted_by_user_id bigint NOT NULL,
  posted_by_impersonator_id bigint,
  posted_at timestamp(6) NOT NULL,
  CONSTRAINT finance_reconciliation_line_postings_bank_account_fkey
    FOREIGN KEY (bank_account_id, company_id)
    REFERENCES finance_reconciliation_bank_accounts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_reconciliation_line_postings_line_fkey
    FOREIGN KEY (statement_line_id, company_id)
    REFERENCES finance_reconciliation_statement_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_reconciliation_line_postings_entry_number
    CHECK (entry_number > 0),
  CONSTRAINT finance_reconciliation_line_postings_kind
    CHECK (kind IN ('charge', 'interest')),
  CONSTRAINT finance_reconciliation_line_postings_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT finance_reconciliation_line_postings_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT finance_reconciliation_line_postings_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  CONSTRAINT finance_reconciliation_line_postings_amounts
    CHECK (transaction_amount > 0 AND functional_amount > 0
      AND (currency_code <> book_currency_code OR functional_amount = transaction_amount))
);

CREATE UNIQUE INDEX finance_reconciliation_line_postings_company_line_unique
  ON finance_reconciliation_statement_line_postings (company_id, statement_line_id);

CREATE UNIQUE INDEX finance_reconciliation_line_postings_company_entry_unique
  ON finance_reconciliation_statement_line_postings (company_id, entry_id);

CREATE INDEX finance_reconciliation_line_postings_bank_account_index
  ON finance_reconciliation_statement_line_postings (company_id, bank_account_id);

CREATE FUNCTION finance_reconciliation_stamp_line_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  acct record;
BEGIN
  SELECT currency_code, book_currency_code INTO acct
  FROM finance_reconciliation_bank_accounts
  WHERE id = NEW.bank_account_id AND company_id = NEW.company_id;

  IF acct IS NULL
     OR NEW.currency_code <> acct.currency_code
     OR NEW.book_currency_code <> acct.book_currency_code THEN
    RAISE EXCEPTION 'statement line posting currency %/% must match bank account % currency %/%',
      NEW.currency_code, NEW.book_currency_code, NEW.bank_account_id,
      acct.currency_code, acct.book_currency_code
      USING ERRCODE = 'check_violation';
  END IF;

  NEW.posted_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_reconciliation_line_postings_stamp
  BEFORE INSERT ON finance_reconciliation_statement_line_postings
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_stamp_line_posting();

CREATE TRIGGER finance_reconciliation_line_postings_append_only
  BEFORE UPDATE OR DELETE ON finance_reconciliation_statement_line_postings
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_refuse_change();

CREATE TRIGGER finance_reconciliation_line_postings_no_truncate
  BEFORE TRUNCATE ON finance_reconciliation_statement_line_postings
  FOR EACH STATEMENT EXECUTE FUNCTION finance_reconciliation_refuse_change();

ALTER TABLE finance_reconciliation_reconciliations
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD CONSTRAINT finance_reconciliation_reconciliations_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_reconciliation_reconciliations_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$');

CREATE FUNCTION finance_reconciliation_check_reconciliation_currency() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  acct record;
BEGIN
  SELECT currency_code, book_currency_code INTO acct
  FROM finance_reconciliation_bank_accounts
  WHERE id = NEW.bank_account_id AND company_id = NEW.company_id;

  IF acct IS NULL
     OR NEW.currency_code <> acct.currency_code
     OR NEW.book_currency_code <> acct.book_currency_code THEN
    RAISE EXCEPTION 'reconciliation currency %/% must match bank account % currency %/%',
      NEW.currency_code, NEW.book_currency_code, NEW.bank_account_id,
      acct.currency_code, acct.book_currency_code
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_reconciliation_reconciliations_currency
  BEFORE INSERT ON finance_reconciliation_reconciliations
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_reconciliation_currency();

ALTER TABLE finance_reconciliation_reconciliation_events
  ADD COLUMN functional_book_balance numeric(20, 4),
  ADD CONSTRAINT finance_reconciliation_reconciliation_events_functional_balance
    CHECK ((action = 'finalised') = (functional_book_balance IS NOT NULL));

ALTER TABLE finance_reconciliation_reconciliation_items
  ADD COLUMN functional_amount numeric(20, 4);

ALTER TABLE finance_reconciliation_opening_bridges
  ADD COLUMN currency_code varchar(3) NOT NULL,
  ADD COLUMN book_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_statement_balance numeric(20, 4) NOT NULL,
  ADD COLUMN functional_book_balance numeric(20, 4) NOT NULL,
  ADD COLUMN functional_difference numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_reconciliation_opening_bridges_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_reconciliation_opening_bridges_book_currency_code
    CHECK (book_currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT finance_reconciliation_opening_bridges_exchange_rate
    CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
  ADD CONSTRAINT finance_reconciliation_opening_bridges_functional
    CHECK (currency_code <> book_currency_code
      OR (functional_statement_balance = statement_balance
          AND functional_book_balance = book_balance
          AND functional_difference = 0));

ALTER TABLE finance_reconciliation_opening_items
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
  ADD COLUMN functional_amount numeric(20, 4) NOT NULL,
  ADD CONSTRAINT finance_reconciliation_opening_items_exchange_rate
    CHECK (exchange_rate > 0),
  ADD CONSTRAINT finance_reconciliation_opening_items_functional_amount
    CHECK (functional_amount <> 0 AND (amount > 0) = (functional_amount > 0));

CREATE OR REPLACE FUNCTION finance_reconciliation_opening_bridge_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  acct record;
BEGIN
  SELECT currency_code, book_currency_code INTO acct
  FROM finance_reconciliation_bank_accounts
  WHERE id = NEW.bank_account_id AND company_id = NEW.company_id;

  IF acct IS NULL
     OR NEW.currency_code <> acct.currency_code
     OR NEW.book_currency_code <> acct.book_currency_code THEN
    RAISE EXCEPTION 'opening bridge currency %/% must match bank account % currency %/%',
      NEW.currency_code, NEW.book_currency_code, NEW.bank_account_id,
      acct.currency_code, acct.book_currency_code
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (SELECT 1 FROM finance_reconciliation_reconciliations r
    JOIN finance_reconciliation_reconciliation_events e ON e.reconciliation_id = r.id AND e.action = 'finalised'
    WHERE r.tenant_id = NEW.tenant_id AND r.company_id = NEW.company_id AND r.bank_account_id = NEW.bank_account_id) THEN
    RAISE EXCEPTION 'a finalised reconciliation prevents changing the opening bridge' USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.replaces_bridge_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM finance_reconciliation_opening_bridges b
    WHERE b.id = NEW.replaces_bridge_id AND b.tenant_id = NEW.tenant_id AND b.company_id = NEW.company_id
      AND b.bank_account_id = NEW.bank_account_id AND b.opening_entry_id = NEW.opening_entry_id
      AND b.conversion_date = NEW.conversion_date AND b.functional_book_balance = NEW.functional_book_balance
      AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_opening_bridges r WHERE r.replaces_bridge_id = b.id)
  ) THEN
    RAISE EXCEPTION 'replacement must name the current bridge of the same account and opening entry' USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_reconciliation_matches m
    JOIN finance_reconciliation_match_events e ON e.match_id = m.id AND e.action = 'matched'
    WHERE m.tenant_id = NEW.tenant_id AND m.company_id = NEW.company_id AND m.bank_account_id = NEW.bank_account_id
      AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_match_events u WHERE u.match_id = m.id AND u.action = 'unmatched')
  ) THEN
    RAISE EXCEPTION 'unmatch the account before recording the opening bridge' USING ERRCODE = 'restrict_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_reconciliation_statement_lines s
    WHERE s.tenant_id = NEW.tenant_id AND s.company_id = NEW.company_id
      AND s.bank_account_id = NEW.bank_account_id AND s.line_date < NEW.conversion_date
  ) THEN
    RAISE EXCEPTION 'opening conversion follows an earlier statement line' USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_reconciliation_opening_bridge_complete() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  n bigint;
  total_txn numeric;
  total_func numeric;
BEGIN
  SELECT count(*), COALESCE(sum(amount), 0), COALESCE(sum(functional_amount), 0)
    INTO n, total_txn, total_func
  FROM finance_reconciliation_opening_items
  WHERE bridge_id = NEW.id;

  IF n <> NEW.item_count
     OR NEW.statement_balance - NEW.book_balance + total_txn <> 0
     OR NEW.functional_book_balance - NEW.functional_statement_balance - total_func <> NEW.functional_difference
     OR EXISTS (
       SELECT 1 FROM finance_reconciliation_opening_items
       WHERE bridge_id = NEW.id AND item_date > NEW.conversion_date
     )
     OR (NEW.currency_code = NEW.book_currency_code AND EXISTS (
       SELECT 1 FROM finance_reconciliation_opening_items
       WHERE bridge_id = NEW.id AND (exchange_rate <> 1 OR functional_amount <> amount)
     )) THEN
    RAISE EXCEPTION 'opening bridge % does not reconcile', NEW.id USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;
