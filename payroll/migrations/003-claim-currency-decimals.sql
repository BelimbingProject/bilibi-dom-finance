-- A claim amount takes its currency's decimals (ADR 48): People now sends a
-- dinar claim with three. The check allowed only two, so such a claim could
-- not be copied. No currency has more than four; stored rows are unchanged.
ALTER TABLE finance_payroll_source_claims
    DROP CONSTRAINT finance_payroll_source_claims_amount_check,
    ADD CONSTRAINT finance_payroll_source_claims_amount_check
        CHECK (amount ~ '^[0-9]+(\.[0-9]{1,4})?$');
