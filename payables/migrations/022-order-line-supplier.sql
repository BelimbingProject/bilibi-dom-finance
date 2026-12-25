-- The order source's own supplier ID on each copied order line, and on the
-- supplier it belongs to, so a bill form offers a supplier's own orders.
ALTER TABLE finance_payables_order_lines
  ADD COLUMN supplier_id bigint CHECK (supplier_id > 0);
ALTER TABLE finance_payables_vendors
  ADD COLUMN order_supplier_id bigint CHECK (order_supplier_id > 0);

-- Rows copied before this version take both from the recorded events that
-- brought them. An event already deleted by its keep time leaves the column
-- empty; the order's next event fills it.
UPDATE finance_payables_order_lines l
SET supplier_id = (e.payload ->> 'supplier_id')::bigint
FROM base_events e
WHERE e.tenant_id = l.tenant_id
  AND e.publisher = 'supply_chain/purchasing'
  AND e.event_key = l.order_event_key
  AND e.payload ->> 'supplier_id' ~ '^[1-9][0-9]{0,17}$';

UPDATE finance_payables_vendors v
SET order_supplier_id = (e.payload ->> 'supplier_id')::bigint
FROM base_events e
WHERE e.tenant_id = v.tenant_id
  AND e.publisher = 'supply_chain/purchasing'
  AND e.name = 'supply_chain/purchasing.supplier_registered'
  AND e.payload ->> 'company_id' = v.company_id::text
  AND e.payload ->> 'party_kind' = v.record_kind
  AND e.payload ->> 'party_id' = v.record_id
  AND e.payload ->> 'supplier_id' ~ '^[1-9][0-9]{0,17}$';

CREATE INDEX finance_payables_vendors_order_supplier_index
  ON finance_payables_vendors (tenant_id, company_id, order_supplier_id)
  WHERE order_supplier_id IS NOT NULL;
CREATE INDEX finance_payables_order_lines_supplier_index
  ON finance_payables_order_lines (tenant_id, company_id, supplier_id);
