-- finance/ledger 017: transaction currency provenance on journal lines and
-- posted entry lines.
--
-- Every line records the original transaction currency, the exchange rate
-- from that currency to the book's functional currency (`1 transaction_currency
-- = exchange_rate book_currency`), and the exact transaction-currency debit or
-- credit alongside the functional-currency `debit` and `credit`.
--
-- Functional-currency `debit` and `credit` remain balanced on every journal
-- and posted entry (`SUM(debit) = SUM(credit)`). Single-currency postings set
-- `transaction_currency_code` to the book's currency, `exchange_rate = 1`, and
-- `transaction_debit`/`transaction_credit` equal to `debit`/`credit`.

ALTER TABLE finance_ledger_entry_lines
  ADD COLUMN transaction_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL,
  ADD COLUMN transaction_debit numeric(20, 4) NOT NULL,
  ADD COLUMN transaction_credit numeric(20, 4) NOT NULL,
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

CREATE FUNCTION finance_ledger_check_entry_line_currency() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  book_currency varchar(3);
BEGIN
  SELECT currency_code INTO book_currency
  FROM finance_ledger_entries
  WHERE id = NEW.entry_id AND company_id = NEW.company_id;

  IF FOUND AND NEW.transaction_currency_code = book_currency THEN
    IF NEW.exchange_rate <> 1 THEN
      RAISE EXCEPTION 'entry line % uses book currency % so exchange_rate must be 1',
        NEW.line_number, book_currency
        USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.transaction_debit <> NEW.debit OR NEW.transaction_credit <> NEW.credit THEN
      RAISE EXCEPTION 'entry line % uses book currency % so transaction amounts must equal functional amounts',
        NEW.line_number, book_currency
        USING ERRCODE = 'check_violation';
    END IF;
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_entry_lines_currency
  BEFORE INSERT ON finance_ledger_entry_lines
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_check_entry_line_currency();

ALTER TABLE finance_ledger_journal_lines
  ADD COLUMN transaction_currency_code varchar(3) NOT NULL,
  ADD COLUMN exchange_rate numeric(30, 12) NOT NULL,
  ADD COLUMN transaction_debit numeric(20, 4) NOT NULL,
  ADD COLUMN transaction_credit numeric(20, 4) NOT NULL,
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

CREATE FUNCTION finance_ledger_check_journal_line_currency() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  book_currency varchar(3);
BEGIN
  SELECT currency_code INTO book_currency
  FROM finance_ledger_journals
  WHERE id = NEW.journal_id AND company_id = NEW.company_id;

  IF FOUND AND NEW.transaction_currency_code = book_currency THEN
    IF NEW.exchange_rate <> 1 THEN
      RAISE EXCEPTION 'journal line % uses book currency % so exchange_rate must be 1',
        NEW.line_number, book_currency
        USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.transaction_debit <> NEW.debit OR NEW.transaction_credit <> NEW.credit THEN
      RAISE EXCEPTION 'journal line % uses book currency % so transaction amounts must equal functional amounts',
        NEW.line_number, book_currency
        USING ERRCODE = 'check_violation';
    END IF;
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_journal_lines_currency
  BEFORE INSERT ON finance_ledger_journal_lines
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_check_journal_line_currency();
