-- Puts back the rows 013-multi-currency-before.sql kept, with the columns and
-- checks 013 gave the stand-ins. Everything recorded before 013 was in the
-- book's currency: rate 1, functional amounts equal to the amounts, no gain or
-- loss.
DO $$
BEGIN
  IF to_regclass('finance_payables_documents_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_documents;
    ALTER TABLE finance_payables_documents_kept RENAME TO finance_payables_documents;
    ALTER TABLE finance_payables_documents DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_documents
      ADD COLUMN book_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_total_net numeric(20, 4),
      ADD COLUMN functional_total_tax numeric(20, 4),
      ADD COLUMN functional_total numeric(20, 4);
    UPDATE finance_payables_documents
    SET book_currency_code = currency_code, functional_total_net = total_net,
        functional_total_tax = total_tax, functional_total = total;
    ALTER TABLE finance_payables_documents
      ALTER COLUMN book_currency_code SET NOT NULL,
      ALTER COLUMN functional_total_net SET NOT NULL,
      ALTER COLUMN functional_total_tax SET NOT NULL,
      ALTER COLUMN functional_total SET NOT NULL,
      ADD CONSTRAINT finance_payables_documents_book_currency_code
        CHECK (book_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_payables_documents_exchange_rate
        CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
      ADD CONSTRAINT finance_payables_documents_functional_totals
        CHECK (functional_total_net > 0 AND functional_total_tax >= 0
          AND functional_total = functional_total_net + functional_total_tax
          AND (currency_code <> book_currency_code
               OR (functional_total_net = total_net
                   AND functional_total_tax = total_tax
                   AND functional_total = total)));
    ALTER TABLE finance_payables_documents ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_document_lines_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_document_lines;
    ALTER TABLE finance_payables_document_lines_kept RENAME TO finance_payables_document_lines;
    ALTER TABLE finance_payables_document_lines DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_document_lines ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_payables_document_lines SET functional_amount = amount;
    ALTER TABLE finance_payables_document_lines
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_document_lines_functional_amount
        CHECK (functional_amount > 0);
    ALTER TABLE finance_payables_document_lines ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_document_tax_lines_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_document_tax_lines;
    ALTER TABLE finance_payables_document_tax_lines_kept
      RENAME TO finance_payables_document_tax_lines;
    ALTER TABLE finance_payables_document_tax_lines DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_document_tax_lines
      ADD COLUMN functional_taxable_amount numeric(20, 4),
      ADD COLUMN functional_tax_amount numeric(20, 4);
    UPDATE finance_payables_document_tax_lines
    SET functional_taxable_amount = taxable_amount, functional_tax_amount = tax_amount;
    ALTER TABLE finance_payables_document_tax_lines
      ALTER COLUMN functional_taxable_amount SET NOT NULL,
      ALTER COLUMN functional_tax_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_document_tax_lines_functional_amounts
        CHECK (functional_taxable_amount > 0 AND functional_tax_amount >= 0);
    ALTER TABLE finance_payables_document_tax_lines ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_payment_requests_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_payment_requests;
    ALTER TABLE finance_payables_payment_requests_kept
      RENAME TO finance_payables_payment_requests;
    ALTER TABLE finance_payables_payment_requests DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_payment_requests
      ADD COLUMN book_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_payables_payment_requests
    SET book_currency_code = currency_code, functional_amount = amount;
    ALTER TABLE finance_payables_payment_requests
      ALTER COLUMN book_currency_code SET NOT NULL,
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_payment_requests_book_currency_code
        CHECK (book_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_payables_payment_requests_exchange_rate
        CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
      ADD CONSTRAINT finance_payables_payment_requests_functional_amount
        CHECK (functional_amount > 0
          AND (currency_code <> book_currency_code OR functional_amount = amount));
    ALTER TABLE finance_payables_payment_requests ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_payments_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_payments;
    ALTER TABLE finance_payables_payments_kept RENAME TO finance_payables_payments;
    ALTER TABLE finance_payables_payments DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_payments
      ADD COLUMN book_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_amount numeric(20, 4),
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_payables_payments
    SET book_currency_code = currency_code, functional_amount = amount;
    ALTER TABLE finance_payables_payments
      ALTER COLUMN book_currency_code SET NOT NULL,
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_payments_book_currency_code
        CHECK (book_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_payables_payments_exchange_rate
        CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
      ADD CONSTRAINT finance_payables_payments_functional_amount
        CHECK (functional_amount > 0
          AND (currency_code <> book_currency_code
               OR (functional_amount = amount AND realized_fx_gain_loss = 0)));
    ALTER TABLE finance_payables_payments ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_payment_allocations_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_payment_allocations;
    ALTER TABLE finance_payables_payment_allocations_kept
      RENAME TO finance_payables_payment_allocations;
    ALTER TABLE finance_payables_payment_allocations DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_payment_allocations
      ADD COLUMN functional_booking_amount numeric(20, 4),
      ADD COLUMN functional_settlement_amount numeric(20, 4),
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_payables_payment_allocations
    SET functional_booking_amount = amount, functional_settlement_amount = amount;
    ALTER TABLE finance_payables_payment_allocations
      ALTER COLUMN functional_booking_amount SET NOT NULL,
      ALTER COLUMN functional_settlement_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_payment_allocations_functional
        CHECK (functional_booking_amount > 0 AND functional_settlement_amount > 0
          AND functional_booking_amount - functional_settlement_amount = realized_fx_gain_loss);
    ALTER TABLE finance_payables_payment_allocations ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_opening_items_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_opening_items;
    ALTER TABLE finance_payables_opening_items_kept RENAME TO finance_payables_opening_items;
    ALTER TABLE finance_payables_opening_items DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_opening_items
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_outstanding numeric(20, 4);
    UPDATE finance_payables_opening_items i
    SET currency_code = d.currency_code,
        functional_outstanding = (i.source_facts->>'outstanding')::numeric
    FROM finance_payables_documents d
    WHERE d.id = i.document_id AND d.company_id = i.company_id;
    ALTER TABLE finance_payables_opening_items
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN functional_outstanding SET NOT NULL,
      ADD CONSTRAINT finance_payables_opening_items_currency_code
        CHECK (currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_payables_opening_items_exchange_rate
        CHECK (exchange_rate > 0),
      ADD CONSTRAINT finance_payables_opening_items_functional_outstanding
        CHECK (functional_outstanding > 0);
    ALTER TABLE finance_payables_opening_items ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_settlements_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_settlements;
    ALTER TABLE finance_payables_settlements_kept RENAME TO finance_payables_settlements;
    ALTER TABLE finance_payables_settlements DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_settlements
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN book_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_credit_amount numeric(20, 4),
      ADD COLUMN functional_target_amount numeric(20, 4),
      ADD COLUMN functional_cash_amount numeric(20, 4),
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_payables_settlements s
    SET currency_code = d.currency_code, book_currency_code = d.book_currency_code,
        functional_credit_amount = s.amount,
        functional_target_amount = CASE WHEN s.target_document_id IS NOT NULL THEN s.amount END,
        functional_cash_amount = CASE WHEN s.cash_account_id IS NOT NULL THEN s.amount END
    FROM finance_payables_documents d
    WHERE d.id = s.credit_document_id AND d.company_id = s.company_id;
    ALTER TABLE finance_payables_settlements
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN book_currency_code SET NOT NULL,
      ALTER COLUMN functional_credit_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_settlements_currency_code
        CHECK (currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_payables_settlements_book_currency_code
        CHECK (book_currency_code ~ '^[A-Z]{3}$'),
      ADD CONSTRAINT finance_payables_settlements_exchange_rate
        CHECK (exchange_rate > 0 AND (currency_code <> book_currency_code OR exchange_rate = 1)),
      ADD CONSTRAINT finance_payables_settlements_functional
        CHECK (functional_credit_amount > 0
          AND (target_document_id IS NULL) = (functional_target_amount IS NULL)
          AND (cash_account_id IS NULL) = (functional_cash_amount IS NULL)
          AND (functional_target_amount IS NULL OR functional_target_amount > 0)
          AND (functional_cash_amount IS NULL OR functional_cash_amount > 0)
          AND (currency_code <> book_currency_code
               OR (functional_credit_amount = amount
                   AND (functional_target_amount IS NULL OR functional_target_amount = amount)
                   AND (functional_cash_amount IS NULL OR functional_cash_amount = amount)
                   AND realized_fx_gain_loss = 0)));
    ALTER TABLE finance_payables_settlements ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_payment_batches_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_payment_batches;
    ALTER TABLE finance_payables_payment_batches_kept RENAME TO finance_payables_payment_batches;
    ALTER TABLE finance_payables_payment_batches DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_payment_batches
      ADD COLUMN functional_total_amount numeric(20, 4);
    UPDATE finance_payables_payment_batches SET functional_total_amount = total_amount;
    ALTER TABLE finance_payables_payment_batches
      ALTER COLUMN functional_total_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_payment_batches_functional_total_amount
        CHECK (functional_total_amount > 0);
    ALTER TABLE finance_payables_payment_batches ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_payables_payment_batch_items_kept') IS NOT NULL THEN
    DROP TABLE finance_payables_payment_batch_items;
    ALTER TABLE finance_payables_payment_batch_items_kept
      RENAME TO finance_payables_payment_batch_items;
    ALTER TABLE finance_payables_payment_batch_items DISABLE TRIGGER USER;
    ALTER TABLE finance_payables_payment_batch_items
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_payables_payment_batch_items SET functional_amount = amount;
    ALTER TABLE finance_payables_payment_batch_items
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_payables_payment_batch_items_fx
        CHECK (exchange_rate > 0 AND functional_amount > 0);
    ALTER TABLE finance_payables_payment_batch_items ENABLE TRIGGER USER;
  END IF;
END $$;
