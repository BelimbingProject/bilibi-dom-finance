-- Old reimbursements have no known payment day. Do not substitute approval day.
ALTER TABLE finance_payroll_source_claims
    ADD COLUMN reimbursed_at timestamptz,
    ADD COLUMN payment_reference text;

-- Each settlement or link points back to the original claim posting. Its
-- source is the preceding posting (the claim itself on the first attempt).
-- A correction therefore has a fresh owner without losing the original link.
ALTER TABLE finance_payroll_posting_events
    DROP CONSTRAINT finance_payroll_posting_events_source_kind,
    ADD CONSTRAINT finance_payroll_posting_events_source_kind
        CHECK (source_kind IN ('payroll_run','claim','claim_settlement','claim_link')),
    ADD COLUMN claim_posting_id bigint REFERENCES finance_payroll_posting_events(id),
    ADD CONSTRAINT finance_payroll_settlement_original
        CHECK ((source_kind IN ('claim_settlement','claim_link') AND event='posted')
               = (claim_posting_id IS NOT NULL));
CREATE UNIQUE INDEX finance_payroll_settlement_successor
    ON finance_payroll_posting_events (tenant_id, company_id, source_id)
    WHERE claim_posting_id IS NOT NULL;
CREATE INDEX finance_payroll_settlement_claim
    ON finance_payroll_posting_events (tenant_id, company_id, claim_posting_id, id DESC)
    WHERE claim_posting_id IS NOT NULL;
