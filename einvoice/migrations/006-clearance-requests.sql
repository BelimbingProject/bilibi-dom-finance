-- Keep the reviewed input with the document, outside Queue's retention cycle.
-- The sequence identifies the exact submitted event (and hence authority UUID).
CREATE TABLE finance_einvoice_clearance_requests (
  job_id bigint PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  document_id bigint NOT NULL,
  submission_sequence integer NOT NULL,
  -- A refresh has no reason. Only a cancellation carries one.
  reason varchar(300) CHECK (reason IS NULL OR length(trim(reason)) > 0),
  FOREIGN KEY (document_id, company_id)
    REFERENCES finance_einvoice_documents (id, company_id) ON DELETE RESTRICT,
  FOREIGN KEY (document_id, submission_sequence)
    REFERENCES finance_einvoice_status_events (document_id, sequence) ON DELETE RESTRICT
);
CREATE INDEX finance_einvoice_clearance_requests_document
  ON finance_einvoice_clearance_requests (tenant_id, company_id, document_id, (reason IS NULL), job_id DESC);
CREATE TRIGGER finance_einvoice_clearance_requests_append_only
  BEFORE UPDATE OR DELETE ON finance_einvoice_clearance_requests
  FOR EACH ROW EXECUTE FUNCTION finance_einvoice_refuse_change();
CREATE TRIGGER finance_einvoice_clearance_requests_no_truncate
  BEFORE TRUNCATE ON finance_einvoice_clearance_requests
  FOR EACH STATEMENT EXECUTE FUNCTION finance_einvoice_refuse_change();
