-- A request can precede confirmation. Both events describe the same conversion.
CREATE TABLE finance_receivables_conversions (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id bigint NOT NULL,
    company_id bigint NOT NULL,
    order_id bigint NOT NULL CHECK (order_id > 0),
    quotation_id bigint NOT NULL CHECK (quotation_id > 0),
    billed_document_id bigint,
    UNIQUE (tenant_id, company_id, order_id),
    UNIQUE (company_id, billed_document_id),
    FOREIGN KEY (billed_document_id, company_id) REFERENCES finance_receivables_documents(id, company_id),
    FOREIGN KEY (tenant_id, company_id) REFERENCES companies(tenant_id, id)
);
CREATE INDEX finance_receivables_conversions_quotation ON finance_receivables_conversions
    (tenant_id, company_id, quotation_id);
INSERT INTO finance_receivables_conversions (tenant_id, company_id, order_id, quotation_id)
SELECT tenant_id, company_id, order_id, (facts->>'quotation_id')::bigint
FROM finance_receivables_sales_orders WHERE jsonb_typeof(facts->'quotation_id')='number';

UPDATE finance_receivables_conversions c SET billed_document_id=d.id
FROM finance_receivables_documents d
WHERE d.tenant_id=c.tenant_id AND d.company_id=c.company_id
  AND d.source_kind='commerce/quotation' AND d.source_id=c.quotation_id AND d.status='issued'
  AND NOT EXISTS (
      SELECT 1 FROM finance_receivables_conversions other
      WHERE other.tenant_id=c.tenant_id AND other.company_id=c.company_id
        AND other.quotation_id=c.quotation_id AND other.order_id<>c.order_id
  );

-- A request may already have reserved an order whose confirmation has not
-- arrived yet. Only a recorded cancellation removes it from quote lookup.
CREATE VIEW finance_receivables_quotation_orders AS
SELECT c.tenant_id,c.company_id,c.quotation_id,c.order_id,
       COALESCE(o.status='cancelled',false) AS cancelled
FROM finance_receivables_conversions c
LEFT JOIN finance_receivables_sales_orders o USING (tenant_id,company_id,order_id);

-- A zero balance could mean payment. Only issued credit notes for the
-- entire invoice release a cancelled sale for replacement billing.
CREATE VIEW finance_receivables_quotation_invoices AS
SELECT d.tenant_id,d.company_id,d.source_id AS quotation_id,d.id AS document_id,d.status,
       billed.order_id AS billed_order_id,
       (d.status='issued' AND EXISTS (
          SELECT 1 FROM finance_receivables_quotation_orders o
          WHERE o.tenant_id=d.tenant_id AND o.company_id=d.company_id
            AND o.order_id=billed.order_id AND o.cancelled
        ) AND EXISTS (
          SELECT 1 FROM finance_receivables_documents n
          WHERE n.tenant_id=d.tenant_id AND n.company_id=d.company_id
            AND n.credited_document_id=d.id AND n.status='issued'
          HAVING sum(n.total)=d.total
        )) AS released
FROM finance_receivables_documents d
LEFT JOIN finance_receivables_conversions billed
  ON billed.tenant_id=d.tenant_id AND billed.company_id=d.company_id
 AND billed.quotation_id=d.source_id AND billed.billed_document_id=d.id
WHERE d.source_kind='commerce/quotation' AND d.status<>'discarded';

-- Whole invoices exclude all delivery invoices. Two partial deliveries do not
-- exclude each other. Retain conflicting history for reconciliation.
CREATE VIEW finance_receivables_sale_invoices AS
SELECT d.tenant_id,d.company_id,d.id AS document_id,d.status,
       d.source_id AS order_id, false AS partial, true AS matches_order
FROM finance_receivables_documents d
WHERE d.source_kind='commerce/sales_order' AND d.status<>'discarded'
UNION ALL
SELECT d.tenant_id,d.company_id,d.document_id,d.status,c.order_id,false,
       COALESCE(c.order_id=d.billed_order_id, d.status='draft' AND NOT EXISTS (
           SELECT 1 FROM finance_receivables_quotation_orders other
           WHERE other.tenant_id=c.tenant_id AND other.company_id=c.company_id
             AND other.quotation_id=c.quotation_id AND other.order_id<>c.order_id
       ))
FROM finance_receivables_quotation_orders c
JOIN finance_receivables_quotation_invoices d USING (tenant_id,company_id,quotation_id)
WHERE c.order_id=d.billed_order_id OR NOT d.released
UNION ALL
SELECT d.tenant_id,d.company_id,d.id,d.status,o.order_id,false,true
FROM finance_receivables_sales_orders o
JOIN finance_receivables_documents d USING (tenant_id,company_id)
WHERE d.id=o.document_id AND d.status<>'discarded'
UNION ALL
SELECT d.tenant_id,d.company_id,d.id,d.status,s.order_id,true,true
FROM finance_receivables_sales_deliveries s
JOIN finance_receivables_documents d USING (tenant_id,company_id)
WHERE d.id=s.document_id AND d.status<>'discarded';

ALTER TABLE finance_receivables_setups
    ADD COLUMN counter_cash_account_id bigint,
    ADD COLUMN counter_card_account_id bigint,
    ADD COLUMN counter_qr_account_id bigint;
ALTER TABLE finance_receivables_setup_changes
    DROP CONSTRAINT finance_receivables_setup_changes_field,
    ADD CONSTRAINT finance_receivables_setup_changes_field CHECK (field IN (
        'receivable_account_id','income_account_id','cash_discount_account_id',
        'realized_fx_gain_account_id','realized_fx_loss_account_id','customer_deposit_account_id',
        'counter_cash_account_id','counter_card_account_id','counter_qr_account_id'));

CREATE TABLE finance_receivables_counter_sales (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id bigint NOT NULL,
    company_id bigint NOT NULL,
    order_id bigint NOT NULL CHECK (order_id > 0),
    delivery_id bigint NOT NULL CHECK (delivery_id > 0),
    posted jsonb, sale_date date,
    undone jsonb, undo_date date,
    invoice_id bigint, payment_ids jsonb, credit_id bigint,
    waiting_reason text NOT NULL, attempted_at timestamptz, job_id bigint,
    UNIQUE (tenant_id,company_id,order_id),
    UNIQUE (tenant_id,company_id,delivery_id),
    UNIQUE (company_id,invoice_id),
    UNIQUE (company_id,credit_id),
    FOREIGN KEY (tenant_id,company_id) REFERENCES companies(tenant_id,id),
    FOREIGN KEY (invoice_id,company_id) REFERENCES finance_receivables_documents(id,company_id),
    FOREIGN KEY (credit_id,company_id) REFERENCES finance_receivables_documents(id,company_id),
    CHECK ((posted IS NULL) = (sale_date IS NULL)),
    CHECK ((undone IS NULL) = (undo_date IS NULL)),
    CHECK (posted IS NOT NULL OR undone IS NOT NULL),
    CHECK ((invoice_id IS NULL) = (payment_ids IS NULL)),
    CHECK (credit_id IS NULL OR (invoice_id IS NOT NULL AND undone IS NOT NULL))
);
CREATE INDEX finance_receivables_counter_pending ON finance_receivables_counter_sales
    (tenant_id,attempted_at NULLS FIRST,id) WHERE waiting_reason<>'';
