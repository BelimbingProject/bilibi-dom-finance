-- finance/ledger 022: inventory accounting mappings, idempotent event staging,
-- summarised posting batches, and line-level drill-down for Factory events.

CREATE TABLE finance_ledger_inventory_mappings (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  account_role varchar(32) NOT NULL,
  counterpart_role varchar(40) NOT NULL,
  inventory_account_id bigint NOT NULL,
  counterpart_account_id bigint NOT NULL,
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_by_user_id bigint NOT NULL,
  updated_by_impersonator_id bigint,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_inventory_mappings_account_role
    CHECK (account_role IN ('raw_material', 'work_in_progress', 'finished_goods')),
  CONSTRAINT finance_ledger_inventory_mappings_counterpart_role
    CHECK (counterpart_role IN (
      'goods_received_not_invoiced',
      'work_in_progress',
      'cost_of_goods_sold',
      'variance',
      'inventory_transfer'
    )),
  CONSTRAINT finance_ledger_inventory_mappings_inv_account_fkey
    FOREIGN KEY (inventory_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_mappings_cp_account_fkey
    FOREIGN KEY (counterpart_account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT
);
CREATE UNIQUE INDEX finance_ledger_inventory_mappings_company_roles_unique
  ON finance_ledger_inventory_mappings (company_id, account_role, counterpart_role);
CREATE INDEX finance_ledger_inventory_mappings_tenant_company_index
  ON finance_ledger_inventory_mappings (tenant_id, company_id);

CREATE TRIGGER finance_ledger_inventory_mappings_no_truncate
  BEFORE TRUNCATE ON finance_ledger_inventory_mappings
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_inventory_mapping_changes (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  mapping_id bigint NOT NULL,
  action varchar(16) NOT NULL CHECK (action IN ('created', 'updated', 'removed')),
  account_role varchar(32) NOT NULL,
  counterpart_role varchar(40) NOT NULL,
  old_inventory_account_id bigint,
  new_inventory_account_id bigint,
  old_counterpart_account_id bigint,
  new_counterpart_account_id bigint,
  reason varchar(500),
  changed_by_user_id bigint NOT NULL,
  changed_by_impersonator_id bigint,
  changed_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX finance_ledger_inventory_mapping_changes_tenant_company_index
  ON finance_ledger_inventory_mapping_changes (tenant_id, company_id, id);

CREATE TRIGGER finance_ledger_inventory_mapping_changes_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_inventory_mapping_changes
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_inventory_mapping_changes_no_truncate
  BEFORE TRUNCATE ON finance_ledger_inventory_mapping_changes
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_inventory_batches (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  period varchar(7) NOT NULL CHECK (period ~ '^[0-9]{4}-(0[1-9]|1[0-2])$'),
  entry_date date NOT NULL,
  currency_code varchar(3) NOT NULL,
  entry_id bigint,
  status varchar(16) NOT NULL CHECK (status IN ('posted', 'net_zero')),
  event_count integer NOT NULL CHECK (event_count > 0),
  total_debit numeric(20,4) NOT NULL CHECK (total_debit >= 0),
  total_credit numeric(20,4) NOT NULL CHECK (total_credit >= 0),
  posted_by_user_id bigint NOT NULL,
  posted_by_impersonator_id bigint,
  posted_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT finance_ledger_inventory_batches_book_fkey
    FOREIGN KEY (currency_code, company_id)
    REFERENCES finance_ledger_books (currency_code, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_batches_entry_fkey
    FOREIGN KEY (entry_id, company_id)
    REFERENCES finance_ledger_entries (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_batches_status_entry
    CHECK (
      (status = 'posted' AND entry_id IS NOT NULL)
      OR (status = 'net_zero' AND entry_id IS NULL AND total_debit = 0 AND total_credit = 0)
    )
);
CREATE UNIQUE INDEX finance_ledger_inventory_batches_id_company_unique
  ON finance_ledger_inventory_batches (id, company_id);
CREATE UNIQUE INDEX finance_ledger_inventory_batches_entry_unique
  ON finance_ledger_inventory_batches (entry_id) WHERE entry_id IS NOT NULL;
CREATE INDEX finance_ledger_inventory_batches_tenant_company_period_index
  ON finance_ledger_inventory_batches (tenant_id, company_id, period, entry_date, id);

CREATE TRIGGER finance_ledger_inventory_batches_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_inventory_batches
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_inventory_batches_no_truncate
  BEFORE TRUNCATE ON finance_ledger_inventory_batches
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_inventory_batch_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  batch_id bigint NOT NULL,
  entry_id bigint,
  entry_line_id bigint,
  line_number integer,
  account_id bigint NOT NULL,
  cost_center varchar(64),
  dimension_id bigint,
  dimension_value_id bigint,
  debit numeric(20,4) NOT NULL CHECK (debit >= 0),
  credit numeric(20,4) NOT NULL CHECK (credit >= 0),
  raw_net_amount numeric(36,12) NOT NULL,
  event_count integer NOT NULL CHECK (event_count > 0),
  CONSTRAINT finance_ledger_inventory_batch_lines_batch_fkey
    FOREIGN KEY (batch_id, company_id)
    REFERENCES finance_ledger_inventory_batches (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_batch_lines_entry_line_fkey
    FOREIGN KEY (entry_line_id, company_id)
    REFERENCES finance_ledger_entry_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_batch_lines_account_fkey
    FOREIGN KEY (account_id, company_id)
    REFERENCES finance_ledger_accounts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_batch_lines_dim_fkey
    FOREIGN KEY (dimension_value_id, dimension_id, company_id)
    REFERENCES finance_ledger_dimension_values (id, dimension_id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_batch_lines_sides
    CHECK ((debit = 0 AND credit = 0) OR ((debit > 0) <> (credit > 0)))
);
CREATE UNIQUE INDEX finance_ledger_inventory_batch_lines_id_company_unique
  ON finance_ledger_inventory_batch_lines (id, company_id);
CREATE INDEX finance_ledger_inventory_batch_lines_batch_index
  ON finance_ledger_inventory_batch_lines (batch_id, id);
CREATE INDEX finance_ledger_inventory_batch_lines_entry_line_index
  ON finance_ledger_inventory_batch_lines (entry_id, line_number) WHERE entry_id IS NOT NULL;
CREATE INDEX finance_ledger_inventory_batch_lines_tenant_company_index
  ON finance_ledger_inventory_batch_lines (tenant_id, company_id, id);

CREATE TRIGGER finance_ledger_inventory_batch_lines_append_only
  BEFORE UPDATE OR DELETE ON finance_ledger_inventory_batch_lines
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_refuse_record_change();
CREATE TRIGGER finance_ledger_inventory_batch_lines_no_truncate
  BEFORE TRUNCATE ON finance_ledger_inventory_batch_lines
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();

CREATE TABLE finance_ledger_inventory_events (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  base_event_id bigint NOT NULL,
  event_key varchar(255) NOT NULL,
  event_name varchar(100) NOT NULL,
  event_version integer NOT NULL,
  movement_id varchar(128) NOT NULL,
  cost_entry_id bigint NOT NULL,
  transaction_id bigint NOT NULL,
  transaction_entry_id bigint NOT NULL,
  movement_kind varchar(40) NOT NULL,
  transaction_kind varchar(40) NOT NULL,
  entry_kind varchar(40) NOT NULL,
  cost_source varchar(40) NOT NULL,
  item_id bigint NOT NULL,
  sku varchar(128) NOT NULL,
  lot_id bigint,
  lot_code varchar(128),
  lot_kind varchar(32),
  quantity numeric(36,12) NOT NULL,
  native_unit_code varchar(64) NOT NULL,
  unit_cost numeric(36,12) NOT NULL,
  amount numeric(36,12) NOT NULL,
  currency_code varchar(3) NOT NULL,
  effective_date date NOT NULL,
  period varchar(7) NOT NULL CHECK (period ~ '^[0-9]{4}-(0[1-9]|1[0-2])$'),
  closing_id bigint,
  closing_run_number integer,
  account_role varchar(32) NOT NULL,
  counterpart_role varchar(40) NOT NULL,
  cost_center varchar(64),
  reverses_transaction_id bigint,
  reverses_movement_id varchar(128),
  reversal_reason text,
  source_reference jsonb NOT NULL,
  analytical_dimensions jsonb NOT NULL,
  status varchar(16) NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'held', 'posted')),
  hold_code varchar(64),
  hold_message text,
  batch_id bigint,
  inventory_batch_line_id bigint,
  counterpart_batch_line_id bigint,
  received_at timestamptz NOT NULL DEFAULT now(),
  posted_at timestamptz,
  CONSTRAINT finance_ledger_inventory_events_batch_fkey
    FOREIGN KEY (batch_id, company_id)
    REFERENCES finance_ledger_inventory_batches (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_events_inv_line_fkey
    FOREIGN KEY (inventory_batch_line_id, company_id)
    REFERENCES finance_ledger_inventory_batch_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_events_cp_line_fkey
    FOREIGN KEY (counterpart_batch_line_id, company_id)
    REFERENCES finance_ledger_inventory_batch_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT finance_ledger_inventory_events_posted_fields
    CHECK (
      (status = 'posted' AND batch_id IS NOT NULL AND posted_at IS NOT NULL)
      OR (status <> 'posted' AND batch_id IS NULL AND inventory_batch_line_id IS NULL AND counterpart_batch_line_id IS NULL AND posted_at IS NULL)
    )
);
CREATE UNIQUE INDEX finance_ledger_inventory_events_tenant_key_unique
  ON finance_ledger_inventory_events (tenant_id, event_key);
CREATE INDEX finance_ledger_inventory_events_period_status_index
  ON finance_ledger_inventory_events (tenant_id, company_id, period, status, effective_date, id);
CREATE INDEX finance_ledger_inventory_events_status_index
  ON finance_ledger_inventory_events (tenant_id, company_id, status, id);
CREATE INDEX finance_ledger_inventory_events_batch_index
  ON finance_ledger_inventory_events (batch_id, id) WHERE batch_id IS NOT NULL;
CREATE INDEX finance_ledger_inventory_events_inv_line_index
  ON finance_ledger_inventory_events (inventory_batch_line_id) WHERE inventory_batch_line_id IS NOT NULL;
CREATE INDEX finance_ledger_inventory_events_cp_line_index
  ON finance_ledger_inventory_events (counterpart_batch_line_id) WHERE counterpart_batch_line_id IS NOT NULL;

CREATE FUNCTION finance_ledger_freeze_posted_inventory_event() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'posted and staged inventory events cannot be deleted'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status = 'posted' THEN
    RAISE EXCEPTION 'posted inventory event % is immutable', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF (
    NEW.tenant_id, NEW.company_id, NEW.base_event_id, NEW.event_key, NEW.event_name,
    NEW.event_version, NEW.movement_id, NEW.cost_entry_id, NEW.transaction_id,
    NEW.transaction_entry_id, NEW.movement_kind, NEW.transaction_kind, NEW.entry_kind,
    NEW.cost_source, NEW.item_id, NEW.sku, NEW.lot_id, NEW.lot_code, NEW.lot_kind,
    NEW.quantity, NEW.native_unit_code, NEW.unit_cost, NEW.amount, NEW.currency_code,
    NEW.effective_date, NEW.period, NEW.closing_id, NEW.closing_run_number,
    NEW.account_role, NEW.counterpart_role, NEW.cost_center, NEW.reverses_transaction_id,
    NEW.reverses_movement_id, NEW.reversal_reason, NEW.source_reference,
    NEW.analytical_dimensions, NEW.received_at
  ) IS DISTINCT FROM (
    OLD.tenant_id, OLD.company_id, OLD.base_event_id, OLD.event_key, OLD.event_name,
    OLD.event_version, OLD.movement_id, OLD.cost_entry_id, OLD.transaction_id,
    OLD.transaction_entry_id, OLD.movement_kind, OLD.transaction_kind, OLD.entry_kind,
    OLD.cost_source, OLD.item_id, OLD.sku, OLD.lot_id, OLD.lot_code, OLD.lot_kind,
    OLD.quantity, OLD.native_unit_code, OLD.unit_cost, OLD.amount, OLD.currency_code,
    OLD.effective_date, OLD.period, OLD.closing_id, OLD.closing_run_number,
    OLD.account_role, OLD.counterpart_role, OLD.cost_center, OLD.reverses_transaction_id,
    OLD.reverses_movement_id, OLD.reversal_reason, OLD.source_reference,
    OLD.analytical_dimensions, OLD.received_at
  ) THEN
    RAISE EXCEPTION 'inventory event % immutable payload fields cannot change', OLD.id
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER finance_ledger_inventory_events_freeze
  BEFORE UPDATE OR DELETE ON finance_ledger_inventory_events
  FOR EACH ROW EXECUTE FUNCTION finance_ledger_freeze_posted_inventory_event();
CREATE TRIGGER finance_ledger_inventory_events_no_truncate
  BEFORE TRUNCATE ON finance_ledger_inventory_events
  FOR EACH STATEMENT EXECUTE FUNCTION finance_ledger_refuse_record_change();
