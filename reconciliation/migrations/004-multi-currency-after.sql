-- Puts back the rows 004-multi-currency-before.sql kept, with the columns,
-- checks and triggers 004 gave the stand-ins. Every bank account before 004
-- was in its company's book currency: rate 1, functional amounts equal to the
-- amounts.
DO $$
BEGIN
  IF to_regclass('finance_reconciliation_bank_accounts_kept') IS NULL THEN
    RETURN;
  END IF;

  -- 004's new table points at the stand-in; point it back at the accounts.
  ALTER TABLE finance_reconciliation_statement_line_postings
    DROP CONSTRAINT finance_reconciliation_line_postings_bank_account_fkey;
  DROP TABLE finance_reconciliation_bank_accounts;
  ALTER TABLE finance_reconciliation_bank_accounts_kept
    RENAME TO finance_reconciliation_bank_accounts;
  ALTER TABLE finance_reconciliation_statement_line_postings
    ADD CONSTRAINT finance_reconciliation_line_postings_bank_account_fkey
      FOREIGN KEY (bank_account_id, company_id)
      REFERENCES finance_reconciliation_bank_accounts (id, company_id) ON DELETE RESTRICT;
  ALTER TABLE finance_reconciliation_bank_accounts DISABLE TRIGGER USER;
  ALTER TABLE finance_reconciliation_bank_accounts
    ADD COLUMN currency_code varchar(3),
    ADD COLUMN book_currency_code varchar(3);
  UPDATE finance_reconciliation_bank_accounts a
  SET currency_code = b.currency_code, book_currency_code = b.currency_code
  FROM finance_ledger_books b WHERE b.company_id = a.company_id;
  ALTER TABLE finance_reconciliation_bank_accounts
    ALTER COLUMN currency_code SET NOT NULL,
    ALTER COLUMN book_currency_code SET NOT NULL,
    ADD CONSTRAINT finance_reconciliation_bank_accounts_currency_code
      CHECK (currency_code ~ '^[A-Z]{3}$'),
    ADD CONSTRAINT finance_reconciliation_bank_accounts_book_currency_code
      CHECK (book_currency_code ~ '^[A-Z]{3}$');
  ALTER TABLE finance_reconciliation_bank_accounts ENABLE TRIGGER USER;

  IF to_regclass('finance_reconciliation_statements_kept') IS NOT NULL THEN
    DROP TABLE finance_reconciliation_statements;
    ALTER TABLE finance_reconciliation_statements_kept
      RENAME TO finance_reconciliation_statements;
    ALTER TABLE finance_reconciliation_statements DISABLE TRIGGER USER;
    ALTER TABLE finance_reconciliation_statements ADD COLUMN currency_code varchar(3);
    UPDATE finance_reconciliation_statements s SET currency_code = a.currency_code
    FROM finance_reconciliation_bank_accounts a
    WHERE a.id = s.bank_account_id AND a.company_id = s.company_id;
    ALTER TABLE finance_reconciliation_statements
      ALTER COLUMN currency_code SET NOT NULL,
      ADD CONSTRAINT finance_reconciliation_statements_currency_code
        CHECK (currency_code ~ '^[A-Z]{3}$');
    CREATE TRIGGER finance_reconciliation_statements_currency
      BEFORE INSERT ON finance_reconciliation_statements
      FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_statement_currency();
    ALTER TABLE finance_reconciliation_statements ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_reconciliation_match_entries_kept') IS NOT NULL THEN
    DROP TABLE finance_reconciliation_match_entries;
    ALTER TABLE finance_reconciliation_match_entries_kept
      RENAME TO finance_reconciliation_match_entries;
    ALTER TABLE finance_reconciliation_match_entries DISABLE TRIGGER USER;
    ALTER TABLE finance_reconciliation_match_entries
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN book_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_reconciliation_match_entries m
    SET currency_code = a.currency_code, book_currency_code = a.book_currency_code,
        functional_amount = m.amount
    FROM finance_reconciliation_bank_accounts a
    WHERE a.id = m.bank_account_id AND a.company_id = m.company_id;
    ALTER TABLE finance_reconciliation_match_entries
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN book_currency_code SET NOT NULL,
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_reconciliation_match_entries_currency_code
        CHECK (currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_reconciliation_match_entries_book_currency_code
        CHECK (book_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_reconciliation_match_entries_exchange_rate
        CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
      ADD CONSTRAINT finance_reconciliation_match_entries_functional
        CHECK (currency_code <> book_currency_code OR functional_amount = amount);
    CREATE TRIGGER finance_reconciliation_match_entries_currency
      BEFORE INSERT ON finance_reconciliation_match_entries
      FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_match_entry_currency();
    ALTER TABLE finance_reconciliation_match_entries ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_reconciliation_reconciliations_kept') IS NOT NULL THEN
    DROP TABLE finance_reconciliation_reconciliations;
    ALTER TABLE finance_reconciliation_reconciliations_kept
      RENAME TO finance_reconciliation_reconciliations;
    ALTER TABLE finance_reconciliation_reconciliations DISABLE TRIGGER USER;
    ALTER TABLE finance_reconciliation_reconciliations
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN book_currency_code varchar(3);
    UPDATE finance_reconciliation_reconciliations r
    SET currency_code = a.currency_code, book_currency_code = a.book_currency_code
    FROM finance_reconciliation_bank_accounts a
    WHERE a.id = r.bank_account_id AND a.company_id = r.company_id;
    ALTER TABLE finance_reconciliation_reconciliations
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN book_currency_code SET NOT NULL,
      ADD CONSTRAINT finance_reconciliation_reconciliations_currency_code
        CHECK (currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_reconciliation_reconciliations_book_currency_code
        CHECK (book_currency_code ~ '^[A-Z]{3}$');
    CREATE TRIGGER finance_reconciliation_reconciliations_currency
      BEFORE INSERT ON finance_reconciliation_reconciliations
      FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_reconciliation_currency();
    ALTER TABLE finance_reconciliation_reconciliations ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_reconciliation_reconciliation_events_kept') IS NOT NULL THEN
    DROP TABLE finance_reconciliation_reconciliation_events;
    ALTER TABLE finance_reconciliation_reconciliation_events_kept
      RENAME TO finance_reconciliation_reconciliation_events;
    ALTER TABLE finance_reconciliation_reconciliation_events DISABLE TRIGGER USER;
    ALTER TABLE finance_reconciliation_reconciliation_events
      ADD COLUMN functional_book_balance numeric(20, 4);
    UPDATE finance_reconciliation_reconciliation_events
    SET functional_book_balance = book_balance WHERE action = 'finalised';
    ALTER TABLE finance_reconciliation_reconciliation_events
      ADD CONSTRAINT finance_reconciliation_reconciliation_events_functional_balance
        CHECK ((action = 'finalised') = (functional_book_balance IS NOT NULL));
    ALTER TABLE finance_reconciliation_reconciliation_events ENABLE TRIGGER USER;
  END IF;

  -- 004 itself gave items this column, as null. An entry or opening item
  -- carries its functional amount; a statement line or timing item does not.
  ALTER TABLE finance_reconciliation_reconciliation_items DISABLE TRIGGER USER;
  UPDATE finance_reconciliation_reconciliation_items
  SET functional_amount = amount WHERE kind IN ('entry', 'opening_item');
  ALTER TABLE finance_reconciliation_reconciliation_items ENABLE TRIGGER USER;

  IF to_regclass('finance_reconciliation_opening_bridges_kept') IS NOT NULL THEN
    DROP TABLE finance_reconciliation_opening_bridges;
    ALTER TABLE finance_reconciliation_opening_bridges_kept
      RENAME TO finance_reconciliation_opening_bridges;
    ALTER TABLE finance_reconciliation_opening_bridges DISABLE TRIGGER USER;
    ALTER TABLE finance_reconciliation_opening_bridges
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN book_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_statement_balance numeric(20, 4),
      ADD COLUMN functional_book_balance numeric(20, 4),
      ADD COLUMN functional_difference numeric(20, 4);
    UPDATE finance_reconciliation_opening_bridges o
    SET currency_code = a.currency_code, book_currency_code = a.book_currency_code,
        functional_statement_balance = o.statement_balance,
        functional_book_balance = o.book_balance, functional_difference = 0
    FROM finance_reconciliation_bank_accounts a
    WHERE a.id = o.bank_account_id AND a.company_id = o.company_id;
    ALTER TABLE finance_reconciliation_opening_bridges
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN book_currency_code SET NOT NULL,
      ALTER COLUMN functional_statement_balance SET NOT NULL,
      ALTER COLUMN functional_book_balance SET NOT NULL,
      ALTER COLUMN functional_difference SET NOT NULL,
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
    ALTER TABLE finance_reconciliation_opening_bridges ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_reconciliation_opening_items_kept') IS NOT NULL THEN
    DROP TABLE finance_reconciliation_opening_items;
    ALTER TABLE finance_reconciliation_opening_items_kept
      RENAME TO finance_reconciliation_opening_items;
    ALTER TABLE finance_reconciliation_opening_items DISABLE TRIGGER USER;
    ALTER TABLE finance_reconciliation_opening_items
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_reconciliation_opening_items SET functional_amount = amount;
    ALTER TABLE finance_reconciliation_opening_items
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_reconciliation_opening_items_exchange_rate
        CHECK (exchange_rate > 0),
      ADD CONSTRAINT finance_reconciliation_opening_items_functional_amount
        CHECK (functional_amount <> 0 AND (amount > 0) = (functional_amount > 0));
    ALTER TABLE finance_reconciliation_opening_items ENABLE TRIGGER USER;
  END IF;
END $$;
