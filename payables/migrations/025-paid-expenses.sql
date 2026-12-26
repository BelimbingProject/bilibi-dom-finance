-- 024 defaulted old requests to unpaid. A direct expense creates the bill,
-- the full request and its posted payment in one audited write. The action
-- name alone misses agent plans and a trace can cover more than one step,
-- so follow the actual allocations to the records created together.
-- The migration transaction holds the table lock while repairing even the
-- requests already in batches. Do not rewrite those batches or their files.
ALTER TABLE finance_payables_payment_requests
  ADD COLUMN IF NOT EXISTS needs_paid_review boolean NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS bank_review_resolved boolean NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS legacy_paid_review boolean NOT NULL DEFAULT false,
  DISABLE TRIGGER finance_payables_payment_requests_append_only;

WITH created AS MATERIALIZED (
  SELECT tenant_id, auditable_type, auditable_id, trace_id
  FROM base_audit_mutations
  WHERE event='created' AND source='boundary' AND trace_id IS NOT NULL
    AND auditable_type IN ('finance.payables.document',
                           'finance.payables.payment_request',
                           'finance.payables.payment')
), expenses AS (
  SELECT e.tenant_id,e.company_id,e.request_id,e.actor_user_id,a.amount,
         r.trace_id IS NOT NULL AND b.trace_id IS NOT NULL AND m.trace_id IS NOT NULL AS proven
  FROM finance_payables_payment_request_events e
  JOIN finance_payables_payment_request_allocations a
    ON a.tenant_id=e.tenant_id AND a.company_id=e.company_id AND a.request_id=e.request_id
  JOIN finance_payables_documents d
    ON d.tenant_id=e.tenant_id AND d.company_id=e.company_id AND d.id=a.document_id
   AND d.document_type='bill' AND d.total=a.amount
  JOIN finance_payables_payment_allocations p
    ON p.tenant_id=e.tenant_id AND p.company_id=e.company_id AND p.payment_id=e.payment_id
   AND p.document_id=d.id AND p.amount=a.amount
  LEFT JOIN created r ON r.tenant_id=e.tenant_id AND r.auditable_type='finance.payables.payment_request'
                AND r.auditable_id=e.request_id::text
  LEFT JOIN created b ON b.tenant_id=e.tenant_id AND b.auditable_type='finance.payables.document'
                AND b.auditable_id=d.id::text
  LEFT JOIN created m ON m.tenant_id=e.tenant_id AND m.auditable_type='finance.payables.payment'
                AND m.auditable_id=e.payment_id::text
  WHERE e.event='posted'
    AND d.created_by_user_id=e.actor_user_id AND d.approved_by_user_id=e.actor_user_id
    AND d.posted_by_user_id=e.actor_user_id AND d.party_key LIKE 'vendor:%'
    AND d.created_by_impersonator_id IS NOT DISTINCT FROM e.actor_impersonator_id
    AND (r.trace_id IS NULL OR b.trace_id IS NULL OR r.trace_id=b.trace_id)
    AND (r.trace_id IS NULL OR m.trace_id IS NULL OR r.trace_id=m.trace_id)
    AND (b.trace_id IS NULL OR m.trace_id IS NULL OR b.trace_id=m.trace_id)
)
-- A removed audit month cannot prove payment. Hold only otherwise
-- indistinguishable old requests until the bank outcome is known.
UPDATE finance_payables_payment_requests r
SET already_paid=x.proven, needs_paid_review=NOT x.proven, legacy_paid_review=true
FROM expenses x
WHERE r.tenant_id=x.tenant_id AND r.company_id=x.company_id AND r.id=x.request_id
  AND r.amount=x.amount AND r.submitted_by_user_id=x.actor_user_id AND NOT r.already_paid
  AND r.submitted_at < (
    SELECT applied_at AT TIME ZONE 'UTC' FROM bilibi_migrations
    WHERE version='finance-payables-024-already-paid')
  AND NOT EXISTS (
    SELECT 1 FROM base_audit_mutations a
    WHERE a.tenant_id=r.tenant_id AND a.auditable_type='finance.payables.payment_request'
      AND a.auditable_id=r.id::text AND a.source='boundary' AND a.event='updated'
      AND a.old_values ? 'already_paid' AND a.new_values ? 'already_paid'
      AND a.old_values->'already_paid' IS DISTINCT FROM a.new_values->'already_paid'
  );

CREATE OR REPLACE VIEW finance_payables_current_batch_attempt AS
SELECT i.id,i.tenant_id,i.company_id,i.request_id,i.batch_id,i.status
FROM finance_payables_payment_batch_items i
WHERE i.status<>'cancelled' AND NOT EXISTS (
  SELECT 1 FROM finance_payables_payment_batch_items newer
  WHERE newer.tenant_id=i.tenant_id AND newer.company_id=i.company_id
    AND newer.request_id=i.request_id AND newer.id>i.id AND newer.status<>'cancelled'
);

CREATE OR REPLACE VIEW finance_payables_importing_batch_returns AS
SELECT c.tenant_id,c.company_id,c.batch_id
FROM finance_payables_payment_batch_confirmations c
WHERE c.rejected_item_id IS NULL
  AND pg_xact_status(((pg_current_xact_id()::text::bigint >> 32 << 32) | c.xmin::text::bigint)::text::xid8)='in progress';

UPDATE finance_payables_payment_requests r
SET needs_paid_review=false, bank_review_resolved=true
WHERE r.legacy_paid_review AND (r.already_paid OR r.needs_paid_review)
  AND EXISTS (
    SELECT 1 FROM finance_payables_current_batch_attempt i
    WHERE i.tenant_id=r.tenant_id AND i.company_id=r.company_id AND i.request_id=r.id
      AND i.status IN ('accepted', 'rejected')
      AND NOT EXISTS (
        SELECT 1 FROM finance_payables_payment_batch_confirmations c
        WHERE c.tenant_id=i.tenant_id AND c.company_id=i.company_id AND c.rejected_item_id=i.id
      )
  );

ALTER TABLE finance_payables_payment_requests
  ENABLE TRIGGER finance_payables_payment_requests_append_only;

-- An audited paid-state decision may clear a hold, never introduce one.
CREATE OR REPLACE FUNCTION finance_payables_payment_requests_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION '% is append-only and cannot change once recorded', TG_TABLE_NAME
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF (to_jsonb(NEW) - 'already_paid' - 'needs_paid_review' - 'bank_review_resolved' - 'legacy_paid_review') IS DISTINCT FROM
     (to_jsonb(OLD) - 'already_paid' - 'needs_paid_review' - 'bank_review_resolved' - 'legacy_paid_review')
     OR NEW.needs_paid_review OR OLD.bank_review_resolved
     OR (NEW.legacy_paid_review AND NOT OLD.legacy_paid_review)
  THEN
    RAISE EXCEPTION 'payment request % is append-only; only already_paid may change',
      OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.bank_review_resolved THEN
    IF NOT (OLD.legacy_paid_review AND NEW.legacy_paid_review) OR NOT (OLD.already_paid OR OLD.needs_paid_review)
       OR NEW.already_paid IS DISTINCT FROM OLD.already_paid
       OR NOT EXISTS (
         SELECT 1 FROM finance_payables_current_batch_attempt bi
         JOIN finance_payables_importing_batch_returns f
           ON f.tenant_id=bi.tenant_id AND f.company_id=bi.company_id AND f.batch_id=bi.batch_id
         WHERE bi.tenant_id=NEW.tenant_id AND bi.company_id=NEW.company_id
           AND bi.request_id=NEW.id AND bi.status IN ('accepted', 'rejected')
           AND NOT EXISTS (
             SELECT 1 FROM finance_payables_payment_batch_confirmations c
             WHERE c.tenant_id=bi.tenant_id AND c.company_id=bi.company_id AND c.rejected_item_id=bi.id
           )
       )
    THEN
      RAISE EXCEPTION 'payment request % has no bank review to resolve', NEW.id
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF (NEW.already_paid OR OLD.already_paid OR OLD.needs_paid_review) AND EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_items bi
    WHERE bi.tenant_id = NEW.tenant_id AND bi.company_id = NEW.company_id
      AND bi.request_id = NEW.id
      AND bi.status IN ('pending', 'exported', 'accepted')
  ) THEN
    RAISE EXCEPTION 'payment request % already belongs to an active or accepted payment batch',
      NEW.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION finance_payables_refuse_already_paid_batch_item() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF EXISTS (
    SELECT 1 FROM finance_payables_payment_requests r
    WHERE r.tenant_id=NEW.tenant_id AND r.company_id=NEW.company_id AND r.id=NEW.request_id
      AND (r.already_paid OR r.needs_paid_review OR r.bank_review_resolved)
      AND NOT (
        TG_OP='UPDATE' AND NEW.status='exported' AND OLD.status IS NOT DISTINCT FROM 'rejected'
        AND r.legacy_paid_review AND NOT r.bank_review_resolved
        AND EXISTS (
          SELECT 1 FROM finance_payables_current_batch_attempt i
          JOIN finance_payables_importing_batch_returns f
            ON f.tenant_id=i.tenant_id AND f.company_id=i.company_id AND f.batch_id=i.batch_id
          WHERE i.tenant_id=NEW.tenant_id AND i.company_id=NEW.company_id AND i.id=NEW.id
        )
      )
  ) THEN
    RAISE EXCEPTION 'payment request % was already paid outside a payment file or needs review',
      NEW.request_id
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

-- An old export can still receive a bank answer, including acceptance.
-- 012 requires new items to start pending. 023 only allows acceptance from
-- exported. Keep guarding both admission and every move to exported.
DROP TRIGGER finance_payables_payment_batch_items_not_already_paid
  ON finance_payables_payment_batch_items;
CREATE TRIGGER finance_payables_payment_batch_items_not_already_paid
  BEFORE INSERT OR UPDATE OF status ON finance_payables_payment_batch_items
  FOR EACH ROW WHEN (NEW.status = 'pending')
  EXECUTE FUNCTION finance_payables_refuse_already_paid_batch_item();

DROP TRIGGER IF EXISTS finance_payables_payment_batch_items_export_eligible
  ON finance_payables_payment_batch_items;
CREATE TRIGGER finance_payables_payment_batch_items_export_eligible
  BEFORE UPDATE OF status ON finance_payables_payment_batch_items
  FOR EACH ROW WHEN (NEW.status = 'exported')
  EXECUTE FUNCTION finance_payables_refuse_already_paid_batch_item();
