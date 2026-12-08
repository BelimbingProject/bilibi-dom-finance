-- A preparer's adjustment may be signed: a deduction from a box is a negative
-- value, as a credit note or a reversed cash discount is a negative source
-- row. Existing adjustments are all non-negative, so they need no conversion;
-- this only relaxes the old non-negative check and keeps the size and
-- non-zero rules.

ALTER TABLE finance_sst_return_adjustments
  DROP CONSTRAINT finance_sst_return_adjustments_amounts,
  ADD CONSTRAINT finance_sst_return_adjustments_amounts CHECK (
    (taxable_amount IS NULL OR abs(taxable_amount) < 1E+16)
    AND (tax_amount IS NULL OR abs(tax_amount) < 1E+16)
    AND (action <> 'added' OR taxable_amount <> 0 OR tax_amount <> 0)
  );

-- A cash discount's SST share is its own kind of source row.
ALTER TABLE finance_sst_return_sources
  DROP CONSTRAINT finance_sst_return_sources_measure,
  ADD CONSTRAINT finance_sst_return_sources_measure CHECK (
    measure IN ('documents', 'received', 'unpaid', 'credited_after_due', 'cash_discount')
  );

-- The tariff code of a source row, so a return can break its rows down by it.
ALTER TABLE finance_sst_return_sources
  ADD COLUMN tariff_code varchar(32) NOT NULL DEFAULT '';
