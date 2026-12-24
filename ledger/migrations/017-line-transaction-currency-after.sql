-- Puts back the lines 017-line-transaction-currency-before.sql kept, with the
-- columns and checks 017 gave the stand-in. Lines recorded before 017 were all
-- in the book's currency: rate 1, transaction amounts equal to the amounts.
DO $$
BEGIN
  IF to_regclass('finance_ledger_entry_lines_kept') IS NOT NULL THEN
    DROP TABLE finance_ledger_entry_lines;
    ALTER TABLE finance_ledger_entry_lines_kept RENAME TO finance_ledger_entry_lines;
    ALTER TABLE finance_ledger_entry_lines DISABLE TRIGGER USER;
    ALTER TABLE finance_ledger_entry_lines
      ADD COLUMN transaction_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12),
      ADD COLUMN transaction_debit numeric(20, 4),
      ADD COLUMN transaction_credit numeric(20, 4);
    UPDATE finance_ledger_entry_lines l
    SET transaction_currency_code = e.currency_code, exchange_rate = 1,
        transaction_debit = l.debit, transaction_credit = l.credit
    FROM finance_ledger_entries e
    WHERE e.id = l.entry_id AND e.company_id = l.company_id;
    ALTER TABLE finance_ledger_entry_lines
      ALTER COLUMN transaction_currency_code SET NOT NULL,
      ALTER COLUMN exchange_rate SET NOT NULL,
      ALTER COLUMN transaction_debit SET NOT NULL,
      ALTER COLUMN transaction_credit SET NOT NULL,
      ADD CONSTRAINT finance_ledger_entry_lines_transaction_currency
        CHECK (transaction_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_ledger_entry_lines_exchange_rate
        CHECK (exchange_rate > 0),
      ADD CONSTRAINT finance_ledger_entry_lines_transaction_one_side
        CHECK (
          transaction_debit >= 0
          AND transaction_credit >= 0
          AND (transaction_debit = 0) <> (transaction_credit = 0)
        ),
      ADD CONSTRAINT finance_ledger_entry_lines_transaction_side_match
        CHECK (
          ((debit > 0) = (transaction_debit > 0))
          AND ((credit > 0) = (transaction_credit > 0))
        );
    CREATE TRIGGER finance_ledger_entry_lines_currency
      BEFORE INSERT ON finance_ledger_entry_lines
      FOR EACH ROW EXECUTE FUNCTION finance_ledger_check_entry_line_currency();
    ALTER TABLE finance_ledger_entry_lines ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_ledger_journal_lines_kept') IS NOT NULL THEN
    DROP TABLE finance_ledger_journal_lines;
    ALTER TABLE finance_ledger_journal_lines_kept RENAME TO finance_ledger_journal_lines;
    ALTER TABLE finance_ledger_journal_lines DISABLE TRIGGER USER;
    ALTER TABLE finance_ledger_journal_lines
      ADD COLUMN transaction_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12),
      ADD COLUMN transaction_debit numeric(20, 4),
      ADD COLUMN transaction_credit numeric(20, 4);
    UPDATE finance_ledger_journal_lines l
    SET transaction_currency_code = j.currency_code, exchange_rate = 1,
        transaction_debit = l.debit, transaction_credit = l.credit
    FROM finance_ledger_journals j
    WHERE j.id = l.journal_id AND j.company_id = l.company_id;
    ALTER TABLE finance_ledger_journal_lines
      ALTER COLUMN transaction_currency_code SET NOT NULL,
      ALTER COLUMN exchange_rate SET NOT NULL,
      ALTER COLUMN transaction_debit SET NOT NULL,
      ALTER COLUMN transaction_credit SET NOT NULL,
      ADD CONSTRAINT finance_ledger_journal_lines_transaction_currency
        CHECK (transaction_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_ledger_journal_lines_exchange_rate
        CHECK (exchange_rate > 0),
      ADD CONSTRAINT finance_ledger_journal_lines_transaction_one_side
        CHECK (
          transaction_debit >= 0
          AND transaction_credit >= 0
          AND (transaction_debit = 0) <> (transaction_credit = 0)
        ),
      ADD CONSTRAINT finance_ledger_journal_lines_transaction_side_match
        CHECK (
          ((debit > 0) = (transaction_debit > 0))
          AND ((credit > 0) = (transaction_credit > 0))
        );
    CREATE TRIGGER finance_ledger_journal_lines_currency
      BEFORE INSERT ON finance_ledger_journal_lines
      FOR EACH ROW EXECUTE FUNCTION finance_ledger_check_journal_line_currency();
    ALTER TABLE finance_ledger_journal_lines ENABLE TRIGGER USER;
  END IF;
END $$;
