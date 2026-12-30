-- An imported SST or payroll status is only what the old system reports. It
-- counts as verified once an accountant has checked the authority's
-- acknowledgement kept with the schedule and recorded what they checked. One
-- check per schedule; like the schedule it is never edited.
CREATE TABLE finance_reports_source_period_acknowledgements (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  schedule_id bigint NOT NULL REFERENCES finance_reports_source_periods (id),
  note text NOT NULL CHECK (length(btrim(note)) BETWEEN 1 AND 500),
  checked_by_user_id bigint NOT NULL,
  checked_by_impersonator_id bigint,
  checked_at timestamp(6) NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'UTC'),
  UNIQUE (tenant_id, company_id, schedule_id)
);
CREATE INDEX finance_reports_source_period_acknowledgements_scope ON finance_reports_source_period_acknowledgements (tenant_id, company_id, id);
CREATE TRIGGER finance_reports_source_period_acknowledgement_immutable BEFORE UPDATE OR DELETE ON finance_reports_source_period_acknowledgements
  FOR EACH ROW EXECUTE FUNCTION finance_reports_keep_source_period();
CREATE TRIGGER finance_reports_source_period_acknowledgement_no_truncate BEFORE TRUNCATE ON finance_reports_source_period_acknowledgements
  FOR EACH STATEMENT EXECUTE FUNCTION finance_reports_keep_source_period();
