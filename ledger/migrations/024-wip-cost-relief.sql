-- finance/ledger 024: custom-job Work in Progress cost relief staging and
-- deduplication for factory/production_execution.wip_cost_posted v1.

CREATE TABLE finance_ledger_wip_relief_events (
  id bigint PRIMARY KEY DEFAULT nextval('finance_ledger_inventory_events_id_seq'),
  tenant_id bigint NOT NULL CHECK (tenant_id > 0),
  company_id bigint NOT NULL CHECK (company_id > 0),
  base_event_id bigint NOT NULL CHECK (base_event_id > 0),
  event_key varchar(255) NOT NULL CHECK (length(btrim(event_key)) > 0),
  event_name varchar(100) NOT NULL CHECK (length(btrim(event_name)) > 0),
  event_version integer NOT NULL CHECK (event_version > 0),
  movement_id varchar(128) NOT NULL CHECK (length(btrim(movement_id)) > 0),
  wip_relief_id bigint NOT NULL CHECK (wip_relief_id > 0),
  order_id bigint NOT NULL CHECK (order_id > 0),
  order_code varchar(255) NOT NULL CHECK (length(btrim(order_code)) > 0),
  sales_order_id bigint CHECK (sales_order_id IS NULL OR sales_order_id > 0),
  sales_order_number varchar(128),
  sales_order_line_number integer CHECK (sales_order_line_number IS NULL OR sales_order_line_number > 0),
  delivery_id bigint CHECK (delivery_id IS NULL OR delivery_id > 0),
  return_id bigint CHECK (return_id IS NULL OR return_id > 0),
  movement_kind varchar(40) NOT NULL CHECK (movement_kind = 'wip_relief'),
  reason varchar(32) NOT NULL CHECK (reason IN ('delivery', 'return', 'order_ended', 'cost_adjustment')),
  amount numeric(36,12) NOT NULL CHECK (amount <> 0),
  relieved_amount numeric(36,12) NOT NULL CHECK (relieved_amount = -amount),
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  effective_date date NOT NULL,
  period varchar(7) NOT NULL CHECK (period ~ '^[0-9]{4}-(0[1-9]|1[0-2])$'),
  account_role varchar(32) NOT NULL CHECK (account_role = 'work_in_progress'),
  counterpart_role varchar(40) NOT NULL CHECK (counterpart_role = 'cost_of_goods_sold'),
  cost_center varchar(64),
  source_reference jsonb NOT NULL,
  analytical_dimensions jsonb NOT NULL,
  status varchar(16) NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'held', 'posted')),
  hold_code varchar(64),
  hold_message text,
  batch_id bigint,
  inventory_batch_line_id bigint,
  counterpart_batch_line_id bigint,
  received_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  posted_at timestamptz,
  CONSTRAINT finance_ledger_wip_relief_events_period_matches_date
    CHECK (
      EXTRACT(YEAR FROM effective_date)::int = substring(period FROM 1 FOR 4)::int
      AND EXTRACT(MONTH FROM effective_date)::int = substring(period FROM 6 FOR 2)::int
    ),
  CONSTRAINT finance_ledger_wip_relief_events_batch_fkey
    FOREIGN KEY (batch_id, company_id)
    REFERENCES finance_ledger_inventory_batches (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_wip_relief_events_inv_line_fkey
    FOREIGN KEY (inventory_batch_line_id, company_id)
    REFERENCES finance_ledger_inventory_batch_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_wip_relief_events_cp_line_fkey
    FOREIGN KEY (counterpart_batch_line_id, company_id)
    REFERENCES finance_ledger_inventory_batch_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_wip_relief_events_posted_fields
    CHECK (
      (status = 'posted' AND batch_id IS NOT NULL AND posted_at IS NOT NULL)
      OR (status <> 'posted' AND batch_id IS NULL AND inventory_batch_line_id IS NULL AND counterpart_batch_line_id IS NULL AND posted_at IS NULL)
    )
);

CREATE UNIQUE INDEX finance_ledger_wip_relief_events_movement_unique
  ON finance_ledger_wip_relief_events (tenant_id, company_id, movement_id);
CREATE UNIQUE INDEX finance_ledger_wip_relief_events_relief_unique
  ON finance_ledger_wip_relief_events (tenant_id, company_id, wip_relief_id);
CREATE UNIQUE INDEX finance_ledger_wip_relief_events_tenant_key_unique
  ON finance_ledger_wip_relief_events (tenant_id, event_key);
CREATE INDEX finance_ledger_wip_relief_events_order_index
  ON finance_ledger_wip_relief_events (tenant_id, company_id, order_id, currency_code, id);
CREATE INDEX finance_ledger_wip_relief_events_period_status_index
  ON finance_ledger_wip_relief_events (tenant_id, company_id, period, status, effective_date, id);
CREATE INDEX finance_ledger_wip_relief_events_status_index
  ON finance_ledger_wip_relief_events (tenant_id, company_id, status, id);
CREATE INDEX finance_ledger_wip_relief_events_batch_index
  ON finance_ledger_wip_relief_events (batch_id, id) WHERE batch_id IS NOT NULL;
CREATE INDEX finance_ledger_wip_relief_events_inv_line_index
  ON finance_ledger_wip_relief_events (inventory_batch_line_id) WHERE inventory_batch_line_id IS NOT NULL;
CREATE INDEX finance_ledger_wip_relief_events_cp_line_index
  ON finance_ledger_wip_relief_events (counterpart_batch_line_id) WHERE counterpart_batch_line_id IS NOT NULL;

CREATE FUNCTION finance_ledger_freeze_posted_wip_relief_event() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'posted and staged WIP relief events cannot be deleted'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status = 'posted' THEN
    RAISE EXCEPTION 'posted WIP relief event % is immutable', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF (
    NEW.tenant_id, NEW.company_id, NEW.base_event_id, NEW.event_key, NEW.event_name,
    NEW.event_version, NEW.movement_id, NEW.wip_relief_id, NEW.order_id, NEW.order_code,
    NEW.sales_order_id, NEW.sales_order_number, NEW.sales_order_line_number,
    NEW.delivery_id, NEW.return_id, NEW.movement_kind, NEW.reason, NEW.amount,
    NEW.relieved_amount, NEW.currency_code, NEW.effective_date, NEW.period,
    NEW.account_role, NEW.counterpart_role, NEW.cost_center, NEW.source_reference,
    NEW.analytical_dimensions, NEW.received_at
  ) IS DISTINCT FROM (
    OLD.tenant_id, OLD.company_id, OLD.base_event_id, OLD.event_key, OLD.event_name,
    OLD.event_version, OLD.movement_id, OLD.wip_relief_id, OLD.order_id, OLD.order_code,
    OLD.sales_order_id, OLD.sales_order_number, OLD.sales_order_line_number,
    OLD.delivery_id, OLD.return_id, OLD.movement_kind, OLD.reason, OLD.amount,
    OLD.relieved_amount, OLD.currency_code, OLD.effective_date, OLD.period,
    OLD.account_role, OLD.counterpart_role, OLD.cost_center, OLD.source_reference,
    OLD.analytical_dimensions, OLD.received_at
  ) THEN
    RAISE EXCEPTION 'WIP relief event % immutable payload fields cannot change', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_wip_relief_events_freeze
  BEFORE UPDATE OR DELETE ON finance_ledger_wip_relief_events
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_freeze_posted_wip_relief_event();
CREATE TRIGGER finance_ledger_wip_relief_events_no_truncate
  BEFORE TRUNCATE ON finance_ledger_wip_relief_events
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();
