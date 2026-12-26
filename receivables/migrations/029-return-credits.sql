-- The return keeps its first document for the pending queue and counter undo.
-- Each credit records the quantities it took, including before this upgrade.
CREATE TABLE finance_receivables_return_credits (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id bigint NOT NULL,
    company_id bigint NOT NULL,
    sales_return_id bigint NOT NULL,
    document_id bigint NOT NULL,
    quantities jsonb NOT NULL CHECK (jsonb_typeof(quantities) = 'array'),
    UNIQUE (tenant_id, company_id, document_id),
    FOREIGN KEY (tenant_id, company_id, sales_return_id)
        REFERENCES finance_receivables_sales_returns(tenant_id, company_id, id),
    FOREIGN KEY (document_id, company_id)
        REFERENCES finance_receivables_documents(id, company_id)
);
CREATE INDEX finance_receivables_return_credits_source
    ON finance_receivables_return_credits (tenant_id, company_id, sales_return_id, id);

INSERT INTO finance_receivables_return_credits
    (tenant_id, company_id, sales_return_id, document_id, quantities)
SELECT r.tenant_id, r.company_id, r.id, r.document_id,
       jsonb_agg(jsonb_build_object('order_line_number', p.payload->'lines'->0->'order_line_number',
                                    'quantity', p.payload->'lines'->0->'quantity') ORDER BY p.part_index)
FROM finance_receivables_sales_returns r
JOIN finance_receivables_sales_return_parts p
  ON p.tenant_id=r.tenant_id AND p.company_id=r.company_id AND p.sales_return_id=r.id
WHERE r.document_id IS NOT NULL
GROUP BY r.id;

CREATE TRIGGER finance_receivables_return_credits_guard
    BEFORE UPDATE OR DELETE ON finance_receivables_return_credits
    FOR EACH ROW EXECUTE FUNCTION finance_receivables_refuse_change();

CREATE OR REPLACE FUNCTION finance_receivables_document_source(p_tenant bigint, p_company bigint, p_document bigint)
RETURNS text LANGUAGE sql STABLE AS $$
SELECT CASE
    WHEN EXISTS(SELECT 1 FROM finance_receivables_opening_items WHERE tenant_id = p_tenant AND company_id = p_company AND document_id = p_document) THEN 'opening'
    WHEN EXISTS(SELECT 1 FROM finance_receivables_return_credits WHERE tenant_id = p_tenant AND company_id = p_company AND document_id = p_document) THEN 'sales_order'
    WHEN EXISTS(SELECT 1 FROM finance_receivables_sales_deliveries WHERE tenant_id = p_tenant AND company_id = p_company AND document_id = p_document) THEN 'sales_order'
    WHEN EXISTS(SELECT 1 FROM finance_receivables_sales_orders WHERE tenant_id = p_tenant AND company_id = p_company AND document_id = p_document) THEN 'sales_order'
    ELSE 'ordinary' END
$$;
