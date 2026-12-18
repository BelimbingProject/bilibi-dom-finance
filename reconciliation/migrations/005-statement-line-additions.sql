-- finance/reconciliation 005: controlled single-line additions onto an
-- unfinalised rows-mode bank statement (`finance.reconciliation.statement_line.create`).
--
-- Statements remain never deleted and never truncated. File-backed statements
-- (`source_kind = 'file'`, including every existing statement and every CSV,
-- OFX, or PDF import) stay strictly append-only and immutable forever.
--
-- On an open (unfinalised) rows-mode statement (`source_kind = 'rows'`),
-- adding a single line atomically updates `line_count` (strictly increasing)
-- and, when balances are tracked, `closing_balance`, in the same transaction
-- that inserts the new line(s). Every identity and period column
-- (`bank_account_id`, `statement_number`, `currency_code`, `source_kind`,
-- `file_name`, `file_sha256`, `import_mapping`, `start_date`, `end_date`,
-- `opening_balance`, importer metadata) stays immutable forever. PostgreSQL's
-- `xmin` check in `finance_reconciliation_refuse_closed_part` continues to
-- refuse any standalone line insert outside a statement write, so neither
-- file-backed statements nor statements covered by a finalised reconciliation
-- can ever accept extra lines.

ALTER TABLE finance_reconciliation_statements
  ADD COLUMN source_kind text NOT NULL DEFAULT 'file'
  CHECK (source_kind IN ('file', 'rows'));

DROP TRIGGER finance_reconciliation_statements_append_only ON finance_reconciliation_statements;

CREATE TRIGGER finance_reconciliation_statements_no_delete
  BEFORE DELETE ON finance_reconciliation_statements
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_refuse_change();

CREATE FUNCTION finance_reconciliation_guard_statement_update() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.source_kind <> 'rows' THEN
    RAISE EXCEPTION 'file-backed statement % is immutable and cannot be modified', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.id IS DISTINCT FROM OLD.id
     OR NEW.tenant_id IS DISTINCT FROM OLD.tenant_id
     OR NEW.company_id IS DISTINCT FROM OLD.company_id
     OR NEW.bank_account_id IS DISTINCT FROM OLD.bank_account_id
     OR NEW.statement_number IS DISTINCT FROM OLD.statement_number
     OR NEW.currency_code IS DISTINCT FROM OLD.currency_code
     OR NEW.source_kind IS DISTINCT FROM OLD.source_kind
     OR NEW.file_name IS DISTINCT FROM OLD.file_name
     OR NEW.file_sha256 IS DISTINCT FROM OLD.file_sha256
     OR NEW.import_mapping IS DISTINCT FROM OLD.import_mapping
     OR NEW.start_date IS DISTINCT FROM OLD.start_date
     OR NEW.end_date IS DISTINCT FROM OLD.end_date
     OR NEW.opening_balance IS DISTINCT FROM OLD.opening_balance
     OR NEW.imported_by_user_id IS DISTINCT FROM OLD.imported_by_user_id
     OR NEW.imported_by_impersonator_id IS DISTINCT FROM OLD.imported_by_impersonator_id
     OR NEW.imported_at IS DISTINCT FROM OLD.imported_at THEN
    RAISE EXCEPTION 'finance reconciliation keeps finance_reconciliation_statements rows: UPDATE of immutable columns is refused'
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.line_count <= OLD.line_count THEN
    RAISE EXCEPTION 'statement % line_count may only increase when adding lines', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF (OLD.closing_balance IS NULL) <> (NEW.closing_balance IS NULL) THEN
    RAISE EXCEPTION 'statement % balance tracking cannot be toggled', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF EXISTS (
    SELECT 1
    FROM finance_reconciliation_reconciliations r
    JOIN finance_reconciliation_reconciliation_events e ON e.reconciliation_id = r.id
    WHERE r.tenant_id = OLD.tenant_id
      AND r.company_id = OLD.company_id
      AND r.bank_account_id = OLD.bank_account_id
      AND e.action = 'finalised'
      AND (e.through_statement_number >= OLD.statement_number OR r.end_date >= OLD.end_date)
  ) THEN
    RAISE EXCEPTION 'statement % was counted by a finalised reconciliation and cannot change', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_reconciliation_statements_guard_update
  BEFORE UPDATE ON finance_reconciliation_statements
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_guard_statement_update();

CREATE OR REPLACE FUNCTION finance_reconciliation_check_statement() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  checked_id bigint;
  statement record;
  total_amount numeric;
BEGIN
  IF TG_TABLE_NAME = 'finance_reconciliation_statements' THEN
    checked_id := NEW.id;
  ELSE
    checked_id := NEW.statement_id;

    IF NEW.line_number <> (SELECT line_count FROM finance_reconciliation_statements
                           WHERE id = checked_id) THEN
      RETURN NULL;
    END IF;
  END IF;

  SELECT * INTO statement FROM finance_reconciliation_statements WHERE id = checked_id;

  IF statement.line_count <> (SELECT count(*) FROM finance_reconciliation_statement_lines
                              WHERE statement_id = checked_id) THEN
    RAISE EXCEPTION 'statement % counts % lines but holds a different number',
      checked_id, statement.line_count
      USING ERRCODE = 'check_violation';
  END IF;

  IF EXISTS (
    SELECT 1 FROM finance_reconciliation_statement_lines
    WHERE statement_id = checked_id
      AND (bank_account_id <> statement.bank_account_id
           OR line_date < statement.start_date OR line_date > statement.end_date)
  ) THEN
    RAISE EXCEPTION 'statement % has a line outside its bank account or dates', checked_id
      USING ERRCODE = 'check_violation';
  END IF;

  IF statement.closing_balance IS NOT NULL THEN
    SELECT COALESCE(sum(amount), 0) INTO total_amount
    FROM finance_reconciliation_statement_lines
    WHERE statement_id = checked_id;

    IF statement.opening_balance + total_amount <> statement.closing_balance THEN
      RAISE EXCEPTION 'statement % closing balance % does not match opening balance % plus lines %',
        checked_id, statement.closing_balance, statement.opening_balance, total_amount
        USING ERRCODE = 'check_violation';
    END IF;
  END IF;

  RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER finance_reconciliation_statements_complete_update
  AFTER UPDATE ON finance_reconciliation_statements
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION finance_reconciliation_check_statement();
