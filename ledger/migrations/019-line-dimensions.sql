-- finance/ledger 019: line-level analytical dimension assignments.
--
-- A journal line and a posted entry line may each name one active value of
-- each analytical dimension. The posting transaction checks those tags
-- against the account's requirement rules before anything is stored.
-- A reversal copies the original line's tags and does not re-check the
-- catalog, so a later deactivation or rule change cannot rewrite history.
-- Assignments are append-only, like the lines they belong to.

CREATE UNIQUE INDEX finance_ledger_entry_lines_id_company_unique
  ON finance_ledger_entry_lines (id, company_id);
CREATE UNIQUE INDEX finance_ledger_journal_lines_id_company_unique
  ON finance_ledger_journal_lines (id, company_id);

CREATE TABLE finance_ledger_entry_line_dimensions (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  entry_line_id bigint NOT NULL,
  dimension_id bigint NOT NULL,
  dimension_value_id bigint NOT NULL,
  CONSTRAINT finance_ledger_entry_line_dimensions_line_fkey
    FOREIGN KEY (entry_line_id, company_id)
    REFERENCES finance_ledger_entry_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_entry_line_dimensions_value_fkey
    FOREIGN KEY (dimension_value_id, dimension_id, company_id)
    REFERENCES finance_ledger_dimension_values (id, dimension_id, company_id)
    ON DELETE RESTRICT
);
CREATE UNIQUE INDEX finance_ledger_entry_line_dimensions_line_dimension_unique
  ON finance_ledger_entry_line_dimensions (entry_line_id, dimension_id);
CREATE INDEX finance_ledger_entry_line_dimensions_tenant_company_index
  ON finance_ledger_entry_line_dimensions (tenant_id, company_id);

CREATE FUNCTION finance_ledger_stamp_entry_line_dimension() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  line_tenant bigint;
  line_company bigint;
BEGIN
  SELECT tenant_id, company_id INTO line_tenant, line_company
  FROM finance_ledger_entry_lines WHERE id = NEW.entry_line_id;
  IF NOT FOUND OR line_tenant <> NEW.tenant_id OR line_company <> NEW.company_id THEN
    RAISE EXCEPTION 'entry line % does not belong to tenant % company %',
      NEW.entry_line_id, NEW.tenant_id, NEW.company_id
      USING ERRCODE = 'foreign_key_violation';
  END IF;
  RETURN NEW;
END;
$$;
CREATE TRIGGER finance_ledger_entry_line_dimensions_stamp
  BEFORE INSERT ON finance_ledger_entry_line_dimensions
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_stamp_entry_line_dimension();
CREATE TRIGGER finance_ledger_entry_line_dimensions_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_entry_line_dimensions
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_change();
CREATE TRIGGER finance_ledger_entry_line_dimensions_no_truncate
  BEFORE TRUNCATE ON finance_ledger_entry_line_dimensions
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_change();

CREATE TABLE finance_ledger_journal_line_dimensions (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  journal_line_id bigint NOT NULL,
  dimension_id bigint NOT NULL,
  dimension_value_id bigint NOT NULL,
  CONSTRAINT finance_ledger_journal_line_dimensions_line_fkey
    FOREIGN KEY (journal_line_id, company_id)
    REFERENCES finance_ledger_journal_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_journal_line_dimensions_value_fkey
    FOREIGN KEY (dimension_value_id, dimension_id, company_id)
    REFERENCES finance_ledger_dimension_values (id, dimension_id, company_id)
    ON DELETE RESTRICT
);
CREATE UNIQUE INDEX finance_ledger_journal_line_dimensions_line_dimension_unique
  ON finance_ledger_journal_line_dimensions (journal_line_id, dimension_id);
CREATE INDEX finance_ledger_journal_line_dimensions_tenant_company_index
  ON finance_ledger_journal_line_dimensions (tenant_id, company_id);

CREATE FUNCTION finance_ledger_stamp_journal_line_dimension() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  line_tenant bigint;
  line_company bigint;
BEGIN
  SELECT tenant_id, company_id INTO line_tenant, line_company
  FROM finance_ledger_journal_lines WHERE id = NEW.journal_line_id;
  IF NOT FOUND OR line_tenant <> NEW.tenant_id OR line_company <> NEW.company_id THEN
    RAISE EXCEPTION 'journal line % does not belong to tenant % company %',
      NEW.journal_line_id, NEW.tenant_id, NEW.company_id
      USING ERRCODE = 'foreign_key_violation';
  END IF;
  RETURN NEW;
END;
$$;
CREATE TRIGGER finance_ledger_journal_line_dimensions_stamp
  BEFORE INSERT ON finance_ledger_journal_line_dimensions
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_stamp_journal_line_dimension();
CREATE TRIGGER finance_ledger_journal_line_dimensions_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_journal_line_dimensions
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_change();
CREATE TRIGGER finance_ledger_journal_line_dimensions_no_truncate
  BEFORE TRUNCATE ON finance_ledger_journal_line_dimensions
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_change();
