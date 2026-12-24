-- Puts back the rows 017-multi-currency-before.sql kept, with the columns and
-- checks 017 gave the stand-ins. Everything recorded before 017 was in the
-- book's currency: rate 1, functional amounts equal to the amounts, no gain or
-- loss. Decimal places come from the company's one book, not the default 2.
DO $$
BEGIN
  IF to_regclass('finance_receivables_documents_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_documents;
    ALTER TABLE finance_receivables_documents_kept RENAME TO finance_receivables_documents;
    ALTER TABLE finance_receivables_documents DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_documents
      ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
      ADD COLUMN functional_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) DEFAULT 1,
      ADD COLUMN rate_type varchar(32),
      ADD COLUMN functional_subtotal numeric(20, 4) NOT NULL DEFAULT 0,
      ADD COLUMN functional_tax_total numeric(20, 4) NOT NULL DEFAULT 0,
      ADD COLUMN functional_total numeric(20, 4) NOT NULL DEFAULT 0,
      ADD COLUMN functional_settled_amount numeric(20, 4),
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_receivables_documents
    SET functional_currency_code = currency_code, functional_subtotal = subtotal,
        functional_tax_total = tax_total, functional_total = total,
        functional_settled_amount =
          CASE WHEN kind = 'credit_note' AND status = 'issued' THEN total END;
    UPDATE finance_receivables_documents d SET currency_minor_units = b.minor_units
    FROM finance_ledger_books b WHERE b.company_id = d.company_id;
    ALTER TABLE finance_receivables_documents
      ALTER COLUMN functional_currency_code SET NOT NULL,
      ADD CONSTRAINT finance_receivables_documents_currency_shape
        CHECK (
          currency_code ~ '^[A-Z]{3}$'
          AND functional_currency_code ~ '^[A-Z]{3}$'
          AND currency_minor_units BETWEEN 0 AND 4
          AND (rate_type IS NULL OR btrim(rate_type) <> '')
        ),
      ADD CONSTRAINT finance_receivables_documents_exchange_rate
        CHECK (
          functional_subtotal + functional_tax_total = functional_total
          AND (
            (
              currency_code = functional_currency_code
              AND exchange_rate IS NOT NULL
              AND exchange_rate = 1
              AND rate_type IS NULL
              AND functional_subtotal = subtotal
              AND functional_tax_total = tax_total
              AND functional_total = total
            )
            OR (
              currency_code <> functional_currency_code
              AND (
                (
                  status <> 'issued'
                  AND exchange_rate IS NULL
                  AND functional_subtotal = 0
                  AND functional_tax_total = 0
                  AND functional_total = 0
                )
                OR (
                  exchange_rate IS NOT NULL
                  AND exchange_rate > 0
                  AND functional_subtotal >= 0
                  AND functional_tax_total >= 0
                  AND functional_total >= 0
                  AND (status <> 'issued' OR (total > 0 AND functional_total > 0))
                )
              )
            )
          )
        ),
      ADD CONSTRAINT finance_receivables_documents_credit_fx
        CHECK (
          (
            kind = 'credit_note'
            AND status = 'issued'
            AND functional_settled_amount IS NOT NULL
            AND functional_settled_amount > 0
            AND functional_total - functional_settled_amount = realized_fx_gain_loss
          )
          OR (
            (kind <> 'credit_note' OR status <> 'issued')
            AND functional_settled_amount IS NULL
            AND realized_fx_gain_loss = 0
          )
        );
    ALTER TABLE finance_receivables_documents ENABLE TRIGGER USER;

    -- 017 itself gave these columns, as zero.
    ALTER TABLE finance_receivables_document_tax_lines DISABLE TRIGGER USER;
    UPDATE finance_receivables_document_tax_lines
    SET functional_taxable_amount = taxable_amount, functional_tax_amount = tax_amount;
    ALTER TABLE finance_receivables_document_tax_lines ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_receivables_payments_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_payments;
    ALTER TABLE finance_receivables_payments_kept RENAME TO finance_receivables_payments;
    ALTER TABLE finance_receivables_payments DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_payments
      ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
      ADD COLUMN functional_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN rate_type varchar(32),
      ADD COLUMN functional_amount numeric(20, 4),
      ADD COLUMN functional_discount_total numeric(20, 4) NOT NULL DEFAULT 0,
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_receivables_payments
    SET functional_currency_code = currency_code, functional_amount = amount,
        functional_discount_total = discount_total;
    UPDATE finance_receivables_payments p SET currency_minor_units = b.minor_units
    FROM finance_ledger_books b WHERE b.company_id = p.company_id;
    ALTER TABLE finance_receivables_payments
      ALTER COLUMN functional_currency_code SET NOT NULL,
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_receivables_payments_currency_shape
        CHECK (
          currency_code ~ '^[A-Z]{3}$'
          AND functional_currency_code ~ '^[A-Z]{3}$'
          AND currency_minor_units BETWEEN 0 AND 4
          AND (rate_type IS NULL OR btrim(rate_type) <> '')
        ),
      ADD CONSTRAINT finance_receivables_payments_exchange_rate
        CHECK (
          exchange_rate > 0
          AND functional_amount > 0
          AND functional_discount_total >= 0
          AND (
            currency_code <> functional_currency_code
            OR (
              exchange_rate = 1
              AND rate_type IS NULL
              AND functional_amount = amount
              AND functional_discount_total = discount_total
              AND realized_fx_gain_loss = 0
            )
          )
        );
    ALTER TABLE finance_receivables_payments ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_receivables_allocations_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_allocations;
    ALTER TABLE finance_receivables_allocations_kept RENAME TO finance_receivables_allocations;
    ALTER TABLE finance_receivables_allocations DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_allocations
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN invoice_exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_settled_amount numeric(20, 4),
      ADD COLUMN functional_cash_received numeric(20, 4),
      ADD COLUMN functional_discount_amount numeric(20, 4) NOT NULL DEFAULT 0,
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_receivables_allocations a
    SET currency_code = p.currency_code, functional_settled_amount = a.settled_amount,
        functional_cash_received = a.cash_received,
        functional_discount_amount = a.discount_amount
    FROM finance_receivables_payments p
    WHERE p.id = a.payment_id AND p.company_id = a.company_id;
    ALTER TABLE finance_receivables_allocations
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN functional_settled_amount SET NOT NULL,
      ALTER COLUMN functional_cash_received SET NOT NULL,
      ADD CONSTRAINT finance_receivables_allocations_fx_amounts
        CHECK (
          currency_code ~ '^[A-Z]{3}$'
          AND invoice_exchange_rate > 0
          AND exchange_rate > 0
          AND functional_settled_amount > 0
          AND functional_cash_received > 0
          AND functional_discount_amount >= 0
          AND functional_cash_received + functional_discount_amount - functional_settled_amount = realized_fx_gain_loss
        );
    ALTER TABLE finance_receivables_allocations ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_receivables_write_offs_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_write_offs;
    ALTER TABLE finance_receivables_write_offs_kept RENAME TO finance_receivables_write_offs;
    ALTER TABLE finance_receivables_write_offs DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_write_offs ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_receivables_write_offs SET functional_amount = amount;
    ALTER TABLE finance_receivables_write_offs
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_receivables_write_offs_functional_amount
        CHECK (functional_amount > 0);
    ALTER TABLE finance_receivables_write_offs ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_receivables_write_off_events_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_write_off_events;
    ALTER TABLE finance_receivables_write_off_events_kept
      RENAME TO finance_receivables_write_off_events;
    ALTER TABLE finance_receivables_write_off_events DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_write_off_events ADD COLUMN functional_amount numeric(20, 4);
    UPDATE finance_receivables_write_off_events e SET functional_amount = w.amount
    FROM finance_receivables_write_offs w
    WHERE w.id = e.write_off_id AND w.company_id = e.company_id AND e.event = 'approved';
    ALTER TABLE finance_receivables_write_off_events
      ADD CONSTRAINT finance_receivables_write_off_events_functional_amount
        CHECK (
          (event = 'approved' AND functional_amount IS NOT NULL AND functional_amount > 0)
          OR (event <> 'approved' AND functional_amount IS NULL)
        );
    ALTER TABLE finance_receivables_write_off_events ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_receivables_settlements_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_settlements;
    ALTER TABLE finance_receivables_settlements_kept RENAME TO finance_receivables_settlements;
    ALTER TABLE finance_receivables_settlements DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_settlements
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN functional_amount numeric(20, 4),
      ADD COLUMN target_functional_amount numeric(20, 4),
      ADD COLUMN realized_fx_gain_loss numeric(20, 4) NOT NULL DEFAULT 0;
    UPDATE finance_receivables_settlements s
    SET currency_code = d.currency_code, functional_amount = s.amount,
        target_functional_amount = CASE WHEN s.target_document_id IS NOT NULL THEN s.amount END
    FROM finance_receivables_documents d
    WHERE d.id = s.credit_document_id AND d.company_id = s.company_id;
    ALTER TABLE finance_receivables_settlements
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN functional_amount SET NOT NULL,
      ADD CONSTRAINT finance_receivables_settlements_fx_amounts
        CHECK (
          currency_code ~ '^[A-Z]{3}$'
          AND exchange_rate > 0
          AND functional_amount > 0
          AND (target_functional_amount IS NULL OR target_functional_amount > 0)
          AND (kind <> 'apply' OR target_functional_amount IS NOT NULL)
        );
    ALTER TABLE finance_receivables_settlements ENABLE TRIGGER USER;
  END IF;

  IF to_regclass('finance_receivables_opening_items_kept') IS NOT NULL THEN
    DROP TABLE finance_receivables_opening_items;
    ALTER TABLE finance_receivables_opening_items_kept
      RENAME TO finance_receivables_opening_items;
    ALTER TABLE finance_receivables_opening_items DISABLE TRIGGER USER;
    ALTER TABLE finance_receivables_opening_items
      ADD COLUMN currency_code varchar(3),
      ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
      ADD COLUMN functional_currency_code varchar(3),
      ADD COLUMN exchange_rate numeric(30, 12) NOT NULL DEFAULT 1,
      ADD COLUMN transaction_original_total numeric(20, 4),
      ADD COLUMN transaction_outstanding numeric(20, 4),
      ADD COLUMN functional_original_total numeric(20, 4),
      ADD COLUMN functional_outstanding numeric(20, 4);
    UPDATE finance_receivables_opening_items i
    SET currency_code = d.currency_code, functional_currency_code = d.currency_code,
        currency_minor_units = d.currency_minor_units,
        transaction_original_total = (i.source_facts->>'original_total')::numeric,
        transaction_outstanding = (i.source_facts->>'outstanding')::numeric,
        functional_original_total = (i.source_facts->>'original_total')::numeric,
        functional_outstanding = (i.source_facts->>'outstanding')::numeric
    FROM finance_receivables_documents d
    WHERE d.id = i.document_id AND d.company_id = i.company_id;
    ALTER TABLE finance_receivables_opening_items
      ALTER COLUMN currency_code SET NOT NULL,
      ALTER COLUMN functional_currency_code SET NOT NULL,
      ALTER COLUMN transaction_original_total SET NOT NULL,
      ALTER COLUMN transaction_outstanding SET NOT NULL,
      ALTER COLUMN functional_original_total SET NOT NULL,
      ALTER COLUMN functional_outstanding SET NOT NULL,
      ADD CONSTRAINT finance_receivables_opening_items_currency_shape
        CHECK (
          currency_code ~ '^[A-Z]{3}$'
          AND functional_currency_code ~ '^[A-Z]{3}$'
          AND currency_minor_units BETWEEN 0 AND 4
        ),
      ADD CONSTRAINT finance_receivables_opening_items_fx_amounts
        CHECK (
          exchange_rate > 0
          AND transaction_outstanding > 0
          AND transaction_outstanding <= transaction_original_total
          AND functional_outstanding > 0
          AND functional_original_total >= functional_outstanding
          AND (
            currency_code <> functional_currency_code
            OR (
              exchange_rate = 1
              AND functional_original_total = transaction_original_total
              AND functional_outstanding = transaction_outstanding
            )
          )
        );
    ALTER TABLE finance_receivables_opening_items ENABLE TRIGGER USER;
  END IF;
END $$;
