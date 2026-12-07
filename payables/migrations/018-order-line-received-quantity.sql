-- Stores the net received quantity from Supply Chain's order snapshots on
-- Payables' copied order lines, and flags already-posted bills for review when
-- a later return or reversal drops received quantity below what is billed.
ALTER TABLE finance_payables_order_lines
  ADD COLUMN received_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT finance_payables_order_lines_received_quantity
    CHECK (received_quantity >= 0);

CREATE TABLE finance_payables_match_reviews (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  document_id bigint NOT NULL,
  order_line_id bigint NOT NULL,
  event_key varchar(200) NOT NULL,
  billed_quantity numeric(20, 4) NOT NULL,
  received_quantity numeric(20, 4) NOT NULL,
  reason varchar(500) NOT NULL,
  status varchar(20) NOT NULL DEFAULT 'open',
  resolved_by_user_id bigint,
  resolved_by_impersonator_id bigint,
  resolution_reason varchar(500),
  resolved_at timestamptz,
  inserted_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  CONSTRAINT finance_payables_match_reviews_document_fkey
    FOREIGN KEY (document_id, company_id)
    REFERENCES finance_payables_documents (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_payables_match_reviews_quantities
    CHECK (billed_quantity > 0 AND received_quantity >= 0),
  CONSTRAINT finance_payables_match_reviews_status
    CHECK (status IN ('open', 'resolved')),
  CONSTRAINT finance_payables_match_reviews_resolution
    CHECK ((status = 'open' AND resolved_at IS NULL AND resolution_reason IS NULL)
      OR (status = 'resolved' AND resolved_at IS NOT NULL AND resolution_reason IS NOT NULL))
);

CREATE UNIQUE INDEX finance_payables_match_reviews_open_unique
  ON finance_payables_match_reviews (tenant_id, company_id, document_id, order_line_id)
  WHERE status = 'open';

CREATE INDEX finance_payables_match_reviews_order_line_index
  ON finance_payables_match_reviews (tenant_id, company_id, order_line_id, status);

CREATE INDEX finance_payables_match_reviews_document_index
  ON finance_payables_match_reviews (tenant_id, company_id, document_id, status);

CREATE TRIGGER finance_payables_match_reviews_kept
  BEFORE DELETE ON finance_payables_match_reviews
  FOR EACH ROW EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_match_reviews_no_truncate
  BEFORE TRUNCATE ON finance_payables_match_reviews
  FOR EACH STATEMENT EXECUTE FUNCTION finance_payables_refuse_change();

CREATE TRIGGER finance_payables_match_reviews_identity
  BEFORE UPDATE ON finance_payables_match_reviews
  FOR EACH ROW EXECUTE FUNCTION finance_payables_keep_identity();
