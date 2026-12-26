-- Journals submitted before 012 have no Workflow round. Only their
-- submitter can withdraw them. Every vote still needs a linked round.
CREATE OR REPLACE FUNCTION finance_ledger_record_journal_event() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.event = 'withdrawn' THEN
        IF NOT EXISTS (SELECT 1 FROM finance_ledger_journals
            WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id
              AND id = NEW.journal_id AND submitted_by_user_id = NEW.actor_user_id) THEN
            RAISE EXCEPTION 'journal % is withdrawn by someone other than whoever submitted it', NEW.journal_id
                USING ERRCODE = 'restrict_violation';
        END IF;
    ELSIF NOT EXISTS (SELECT 1 FROM finance_ledger_journal_approvals
        WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND journal_id = NEW.journal_id) THEN
        RAISE EXCEPTION 'journal % has no Workflow approval round; submit it through Workflow', NEW.journal_id
            USING ERRCODE = 'restrict_violation';
    END IF;
    NEW.occurred_at := clock_timestamp() AT TIME ZONE 'UTC';
    RETURN NEW;
END; $$;
