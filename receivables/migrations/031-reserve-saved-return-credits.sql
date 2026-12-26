ALTER TABLE finance_receivables_return_credits
    DISABLE TRIGGER finance_receivables_return_credits_guard;

WITH legacy AS (
    SELECT c.id, c.tenant_id, c.company_id, c.document_id, c.sales_return_id, r.order_id,
           d.credited_document_id
    FROM finance_receivables_return_credits c
    JOIN finance_receivables_sales_returns r
      ON r.tenant_id=c.tenant_id AND r.company_id=c.company_id AND r.id=c.sales_return_id
    JOIN finance_receivables_documents d
      ON d.tenant_id=c.tenant_id AND d.company_id=c.company_id AND d.id=c.document_id
    WHERE NOT EXISTS (
        SELECT 1 FROM jsonb_array_elements(c.quantities) q WHERE q ? 'invoice_line_number'
    )
), saved AS (
    SELECT c.id,
           jsonb_agg(jsonb_build_object(
               'invoice_line_number', billed.line_number,
               'order_line_number', CASE WHEN billed.matches_return THEN billed.original END,
               'quantity', l.quantity::text
           ) ORDER BY l.line_number) AS quantities
    FROM legacy c
    JOIN finance_receivables_document_lines l
      ON l.tenant_id=c.tenant_id AND l.company_id=c.company_id AND l.document_id=c.document_id
    LEFT JOIN LATERAL (
        SELECT b.line_number, original.number AS original,
               EXISTS (
                   SELECT 1 FROM finance_receivables_sale_invoices i
                   WHERE i.tenant_id=c.tenant_id AND i.company_id=c.company_id
                     AND i.document_id=b.document_id AND i.order_id=c.order_id AND i.matches_order
               ) AS matches_return
        FROM finance_receivables_document_lines b
        LEFT JOIN finance_receivables_sales_deliveries s
          ON s.tenant_id=c.tenant_id AND s.company_id=c.company_id AND s.document_id=b.document_id
        LEFT JOIN finance_receivables_sales_delivery_parts p
          ON p.tenant_id=c.tenant_id AND p.company_id=c.company_id
         AND p.sales_delivery_id=s.id AND p.part_index=b.line_number
        CROSS JOIN LATERAL (VALUES (
            CASE WHEN s.id IS NULL THEN b.line_number
                 ELSE (p.payload->'lines'->0->>'order_line_number')::integer END
        )) original(number)
        WHERE b.tenant_id=c.tenant_id AND b.company_id=c.company_id
          AND b.document_id=c.credited_document_id
          AND b.description=l.description AND b.unit_price=l.unit_price
          AND b.price_includes_tax=l.price_includes_tax
          AND b.tax_code_id IS NOT DISTINCT FROM l.tax_code_id
        ORDER BY EXISTS (
            SELECT 1 FROM finance_receivables_sales_return_parts rp
            WHERE rp.tenant_id=c.tenant_id AND rp.company_id=c.company_id
              AND rp.sales_return_id=c.sales_return_id AND rp.part_index=l.line_number
              AND (rp.payload->'lines'->0->>'order_line_number')::integer=original.number
        ) DESC, b.line_number
        LIMIT 1
    ) billed ON true
    GROUP BY c.id
)
UPDATE finance_receivables_return_credits c
SET quantities=coalesce(saved.quantities, '[]'::jsonb)
FROM legacy LEFT JOIN saved USING (id)
WHERE c.id=legacy.id;

ALTER TABLE finance_receivables_return_credits
    ENABLE TRIGGER finance_receivables_return_credits_guard;

ALTER TABLE finance_receivables_sales_returns
    DISABLE TRIGGER finance_receivables_sales_return_guard;

WITH requested AS (
    SELECT p.tenant_id, p.company_id, p.sales_return_id, q.order_line_number, sum(q.quantity) AS quantity
    FROM finance_receivables_sales_return_parts p
    CROSS JOIN LATERAL jsonb_to_recordset(p.payload->'lines') q(order_line_number integer, quantity numeric)
    GROUP BY 1,2,3,4
), reserved AS (
    SELECT c.tenant_id, c.company_id, c.sales_return_id, q.order_line_number, sum(q.quantity) AS quantity
    FROM finance_receivables_return_credits c
    JOIN finance_receivables_documents d
      ON d.tenant_id=c.tenant_id AND d.company_id=c.company_id AND d.id=c.document_id AND d.status<>'discarded'
    CROSS JOIN LATERAL jsonb_to_recordset(c.quantities) q(order_line_number integer, quantity numeric)
    GROUP BY 1,2,3,4
)
UPDATE finance_receivables_sales_returns r
SET document_id=NULL
FROM requested p
LEFT JOIN reserved c USING (tenant_id, company_id, sales_return_id, order_line_number)
WHERE r.tenant_id=p.tenant_id AND r.company_id=p.company_id AND r.id=p.sales_return_id
  AND r.document_id IS NOT NULL AND p.quantity>coalesce(c.quantity,0);

ALTER TABLE finance_receivables_sales_returns
    ENABLE TRIGGER finance_receivables_sales_return_guard;
