-- Supplier refresh touches only lines still missing their order identity.
CREATE INDEX finance_payables_unlinked_order_index
  ON finance_payables_order_lines (tenant_id,company_id,order_id) WHERE supplier_id IS NULL;

-- Purchasing may have been upgraded first. Older Finance understood vendor
-- registration but ignored the new order ID and the party on snapshots.
-- Use the same publisher, company and stable IDs as live delivery.
UPDATE finance_payables_order_lines l
SET supplier_id=(e.payload->>'supplier_id')::bigint
FROM base_events e
WHERE l.supplier_id IS NULL AND e.tenant_id=l.tenant_id
  AND e.publisher='supply_chain/purchasing'
  AND e.name='supply_chain/purchasing.supplier_registered'
  AND e.payload->>'company_id'=l.company_id::text
  AND e.payload->>'order_id'=l.order_id::text
  AND e.payload->>'supplier_id' ~ '^[1-9][0-9]{0,17}$';

UPDATE finance_payables_vendors v
SET order_supplier_id=l.supplier_id
FROM finance_payables_order_lines l
JOIN base_events e ON e.tenant_id=l.tenant_id AND e.event_key=l.order_event_key
WHERE v.order_supplier_id IS NULL AND l.tenant_id=v.tenant_id AND l.company_id=v.company_id
  AND e.publisher='supply_chain/purchasing'
  AND e.payload->>'company_id'=l.company_id::text
  AND e.payload->>'supplier_id'=l.supplier_id::text
  AND e.payload->>'supplier_party_kind'=v.record_kind
  AND e.payload->>'supplier_party_id'=v.record_id;

-- A missing or ambiguous link proves no owner. Match by the publisher's
-- supplier ID within one buying company, never by either party's name.
CREATE VIEW finance_payables_order_owners AS
SELECT l.tenant_id, l.company_id, l.order_line_id, l.order_id, l.supplier_id,
       (SELECT min(v.id) FROM finance_payables_vendors v
        WHERE v.tenant_id=l.tenant_id AND v.company_id=l.company_id
          AND v.order_supplier_id=l.supplier_id HAVING count(*)=1) AS vendor_id
FROM finance_payables_order_lines l;

-- Historical violations are live findings, not changes to posted bills.
-- A supplier link restored by a later event clears an unknown owner.
CREATE VIEW finance_payables_bill_supplier_issues AS
SELECT d.tenant_id, d.company_id, d.id AS document_id, d.party_key,
       x.line_number, x.order_line_id, o.order_id, o.vendor_id AS order_vendor_id
FROM finance_payables_documents d
JOIN finance_payables_document_lines x
  ON x.tenant_id=d.tenant_id AND x.company_id=d.company_id AND x.document_id=d.id
LEFT JOIN finance_payables_order_owners o
  ON o.tenant_id=x.tenant_id AND o.company_id=x.company_id AND o.order_line_id=x.order_line_id
WHERE d.document_type='bill' AND d.status<>'voided' AND x.order_line_id IS NOT NULL
  AND d.party_key IS DISTINCT FROM 'vendor:'||o.vendor_id;

CREATE VIEW finance_payables_request_supplier_issues AS
SELECT a.tenant_id,a.company_id,a.request_id,b.document_id,b.order_line_id
FROM finance_payables_payment_request_allocations a
JOIN finance_payables_bill_supplier_issues b
  ON b.tenant_id=a.tenant_id AND b.company_id=a.company_id AND b.document_id=a.document_id;
