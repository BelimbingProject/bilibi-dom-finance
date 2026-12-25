-- A payment made outside a bank payment file (a direct expense, or a cheque,
-- cash or online-banking payment its request says was already made) never
-- joins a payment batch, so a bank file cannot pay it a second time.
ALTER TABLE finance_payables_payment_requests
  ADD COLUMN already_paid boolean NOT NULL DEFAULT false;

-- No payment recorded before this version is marked automatically, direct
-- expenses included: check the first payment batch after upgrading and mark
-- each payment already made with **Already paid outside this file** or
-- `payment.set_already_paid`.

-- Keep every snapshot column on payment requests append-only while allowing
-- audited flips of `already_paid` when the request is not in an active batch.
CREATE FUNCTION finance_payables_payment_requests_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION '% is append-only and cannot change once recorded', TG_TABLE_NAME
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF (to_jsonb(NEW) - 'already_paid') IS DISTINCT FROM (to_jsonb(OLD) - 'already_paid')
  THEN
    RAISE EXCEPTION 'payment request % is append-only; only already_paid may change',
      OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.already_paid AND EXISTS (
    SELECT 1 FROM finance_payables_payment_batch_items bi
    WHERE bi.company_id = NEW.company_id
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

DROP TRIGGER finance_payables_payment_requests_append_only
  ON finance_payables_payment_requests;

CREATE TRIGGER finance_payables_payment_requests_append_only
  BEFORE UPDATE OR DELETE ON finance_payables_payment_requests
  FOR EACH ROW EXECUTE FUNCTION finance_payables_payment_requests_guard();

-- The last guard: whatever door adds a batch line, or puts a released one back
-- to waiting (undoing a rejection), the database refuses it for a payment
-- already made.
CREATE FUNCTION finance_payables_refuse_already_paid_batch_item() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF EXISTS (
    SELECT 1 FROM finance_payables_payment_requests r
    WHERE r.company_id = NEW.company_id AND r.id = NEW.request_id AND r.already_paid
  ) THEN
    RAISE EXCEPTION 'payment request % was already paid outside a payment file and cannot join a batch',
      NEW.request_id
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER finance_payables_payment_batch_items_not_already_paid
  BEFORE INSERT OR UPDATE OF status ON finance_payables_payment_batch_items
  FOR EACH ROW WHEN (NEW.status IN ('pending', 'exported', 'accepted'))
  EXECUTE FUNCTION finance_payables_refuse_already_paid_batch_item();
