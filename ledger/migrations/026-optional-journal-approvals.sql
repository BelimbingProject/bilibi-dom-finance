-- Companies that already used independent journal approval keep an equivalent
-- one-step Workflow rule on upgrade. Existing Workflow publications and
-- withdrawals are preserved by the helper.
SELECT base_workflow_install_approval_policy(
    tenant_id, company_id, 'finance.ledger.manual_journal', 'finance.ledger.journals.approve',
    'Preserve independent journal approval on upgrade', false
) FROM (
    SELECT DISTINCT j.tenant_id, j.company_id
    FROM finance_ledger_journals j
    JOIN finance_ledger_journal_events e
      ON e.tenant_id = j.tenant_id
     AND e.company_id = j.company_id
     AND e.journal_id = j.id
    WHERE e.event = 'approved'
      AND e.actor_user_id <> j.submitted_by_user_id
      AND (j.submitted_by_impersonator_id IS NULL OR e.actor_user_id <> j.submitted_by_impersonator_id)
      AND (e.actor_impersonator_id IS NULL OR (
           e.actor_impersonator_id <> j.submitted_by_user_id
           AND (j.submitted_by_impersonator_id IS NULL OR e.actor_impersonator_id <> j.submitted_by_impersonator_id)
      ))
    UNION
    SELECT DISTINCT tenant_id, company_id
    FROM finance_ledger_journal_approvals
) AS prior;

ALTER TABLE finance_ledger_journal_events
    DROP CONSTRAINT finance_ledger_journal_events_event,
    ADD CONSTRAINT finance_ledger_journal_events_event
        CHECK (event IN ('approved', 'posted', 'rejected', 'withdrawn')),
    DROP CONSTRAINT finance_ledger_journal_events_entry,
    ADD CONSTRAINT finance_ledger_journal_events_entry
        CHECK ((event IN ('approved', 'posted')) = (entry_id IS NOT NULL));

-- Direct completion ('posted') is allowed only in the transaction that creates
-- the journal, by its submitter, with no Workflow round. Waiting journals keep
-- their round (or pre-Workflow withdrawal path) and can never post directly.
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
    ELSIF NEW.event = 'posted' THEN
        IF NOT EXISTS (SELECT 1 FROM finance_ledger_journals
            WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id
              AND id = NEW.journal_id
              AND submitted_by_user_id = NEW.actor_user_id
              AND submitted_by_impersonator_id IS NOT DISTINCT FROM NEW.actor_impersonator_id
              AND pg_xact_status(
                    ((pg_current_xact_id()::text::bigint >> 32 << 32) | xmin::text::bigint)::text::xid8
                  ) = 'in progress')
           OR EXISTS (SELECT 1 FROM finance_ledger_journal_approvals
               WHERE tenant_id = NEW.tenant_id AND company_id = NEW.company_id AND journal_id = NEW.journal_id) THEN
            RAISE EXCEPTION 'journal % cannot post directly once submitted for approval', NEW.journal_id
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

CREATE OR REPLACE FUNCTION finance_ledger_opening_recognition_balance() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT 1 FROM finance_ledger_accounts a WHERE a.id=NEW.account_id AND a.tenant_id=NEW.tenant_id AND a.company_id=NEW.company_id AND NOT a.is_group AND a.account_type IN ('asset','liability'))
    OR NOT EXISTS(SELECT 1 FROM finance_ledger_opening_balances o JOIN finance_ledger_journal_events j ON j.tenant_id=o.tenant_id AND j.company_id=o.company_id AND j.journal_id=o.journal_id AND j.event IN ('approved','posted') WHERE o.tenant_id=NEW.tenant_id AND o.company_id=NEW.company_id AND j.entry_id=NEW.entry_id)
    OR EXISTS(SELECT 1 FROM finance_ledger_entries e WHERE e.tenant_id=NEW.tenant_id AND e.company_id=NEW.company_id AND e.reverses_entry_id=NEW.entry_id)
    OR NEW.balance<>COALESCE((SELECT sum(l.debit-l.credit) FROM finance_ledger_entry_lines l WHERE l.tenant_id=NEW.tenant_id AND l.company_id=NEW.company_id AND l.entry_id=NEW.entry_id AND l.account_id=NEW.account_id),0)
    THEN RAISE EXCEPTION 'recognition must match an eligible approved opening control, including a reviewed zero' USING ERRCODE='check_violation'; END IF;
    RETURN NEW;
END $$;
