-- finance/einvoice 004: amounts in the document currency's own decimals
-- (none in yen, three in Kuwaiti dinar) and the exchange rate a record was
-- posted at, in full. Every recorded document keeps its figures: they were
-- recorded with two decimals, which `currency_minor_units` says of each.
ALTER TABLE finance_einvoice_documents
  ADD COLUMN currency_minor_units smallint NOT NULL DEFAULT 2,
  ADD CONSTRAINT finance_einvoice_documents_currency_minor_units
    CHECK (currency_minor_units BETWEEN 0 AND 4),
  ALTER COLUMN exchange_rate TYPE numeric(26,12),
  ALTER COLUMN line_extension_amount TYPE numeric(22,4),
  ALTER COLUMN tax_exclusive_amount TYPE numeric(22,4),
  ALTER COLUMN tax_amount TYPE numeric(22,4),
  ALTER COLUMN tax_inclusive_amount TYPE numeric(22,4),
  ALTER COLUMN payable_amount TYPE numeric(22,4);
ALTER TABLE finance_einvoice_documents ALTER COLUMN currency_minor_units DROP DEFAULT;

ALTER TABLE finance_einvoice_document_lines
  ALTER COLUMN subtotal TYPE numeric(22,4),
  ALTER COLUMN discount_amount TYPE numeric(22,4),
  ALTER COLUMN charge_amount TYPE numeric(22,4),
  ALTER COLUMN line_extension_amount TYPE numeric(22,4),
  ALTER COLUMN tax_amount TYPE numeric(22,4);
