-- finance/ledger 021: check each entry and journal balance once per
-- transaction instead of re-summing every line for every inserted row.

CREATE OR REPLACE FUNCTION finance_ledger_check_balance() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
BEGIN
  IF TG_TABLE_NAME = 'finance_ledger_entries' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.entry_id;
  END IF;

  IF current_setting('finance.last_balanced_entry_id', true) = checked_id::text THEN
    RETURN NULL;
  END IF;

  IF NOT EXISTS (SELECT 1 FROM finance_ledger_entry_lines WHERE entry_id = checked_id) THEN
    RAISE EXCEPTION 'journal entry % has no lines', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT sum(debit) - sum(credit) FROM finance_ledger_entry_lines
      WHERE entry_id = checked_id) <> 0 THEN
    RAISE EXCEPTION 'journal entry % does not balance', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  PERFORM set_config('finance.last_balanced_entry_id', checked_id::text, true);
  RETURN NULL;
END
$$;

CREATE OR REPLACE FUNCTION finance_ledger_check_journal_balance() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
BEGIN
  IF TG_TABLE_NAME = 'finance_ledger_journals' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.journal_id;
  END IF;

  IF current_setting('finance.last_balanced_journal_id', true) = checked_id::text THEN
    RETURN NULL;
  END IF;

  IF NOT EXISTS (SELECT 1 FROM finance_ledger_journal_lines WHERE journal_id = checked_id) THEN
    RAISE EXCEPTION 'journal % has no lines', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF (SELECT sum(debit) - sum(credit) FROM finance_ledger_journal_lines
      WHERE journal_id = checked_id) <> 0 THEN
    RAISE EXCEPTION 'journal % does not balance', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  PERFORM set_config('finance.last_balanced_journal_id', checked_id::text, true);
  RETURN NULL;
END
$$;
