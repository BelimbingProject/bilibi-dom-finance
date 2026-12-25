-- Run with psql -X -f on a disposable database. Exercise the real upgrade
-- with existing order history, including a quotation reused after cancellation.
\set ON_ERROR_STOP on
BEGIN;
CREATE SCHEMA quotation_upgrade;
SET LOCAL search_path = quotation_upgrade;
CREATE TABLE companies(tenant_id bigint, id bigint, PRIMARY KEY(tenant_id,id));
CREATE TABLE finance_receivables_sales_orders(
    tenant_id bigint, company_id bigint, order_id bigint, status text, facts jsonb, document_id bigint
);
CREATE TABLE finance_receivables_sales_deliveries(
    tenant_id bigint, company_id bigint, order_id bigint, document_id bigint
);
CREATE TABLE finance_receivables_documents(
    tenant_id bigint, company_id bigint, id bigint, status text, source_kind text, source_id bigint,
    total numeric, credited_document_id bigint, PRIMARY KEY(id,company_id)
);
CREATE TABLE finance_receivables_setups(tenant_id bigint, company_id bigint);
CREATE TABLE finance_receivables_setup_changes(
    field text CONSTRAINT finance_receivables_setup_changes_field CHECK(field<>'')
);
INSERT INTO companies VALUES (1,1),(2,2);
INSERT INTO finance_receivables_setups VALUES (1,1);
INSERT INTO finance_receivables_setup_changes VALUES ('income_account_id');
INSERT INTO finance_receivables_sales_orders VALUES
    (1,1,8,'cancelled','{"quotation_id":7}',NULL),
    (1,1,9,'confirmed','{"quotation_id":7}',NULL),
    (2,2,9,'confirmed','{"quotation_id":7}',NULL);
INSERT INTO finance_receivables_documents VALUES
    (1,1,1,'issued','commerce/quotation',7,106,NULL),
    (2,2,2,'issued','commerce/quotation',7,106,NULL),
    (1,1,3,'issued',NULL,NULL,60,1),
    (1,1,4,'draft',NULL,NULL,46,1);

\ir ../../receivables/migrations/027-sales-billing.sql

DO $$
BEGIN
    ASSERT (SELECT count(*)=3 FROM finance_receivables_conversions);
    ASSERT (SELECT count(*)=1 FROM finance_receivables_setups);
    ASSERT (SELECT count(*)=1 FROM finance_receivables_setup_changes);
    ASSERT (SELECT array_agg(order_id ORDER BY order_id)=ARRAY[8,9]::bigint[]
            FROM finance_receivables_sale_invoices WHERE document_id=1),
        'a draft or partial credit cannot release the replacement';
    UPDATE finance_receivables_documents SET status='issued' WHERE id=4;
    ASSERT (SELECT array_agg(order_id)=ARRAY[8]::bigint[]
            FROM finance_receivables_sale_invoices WHERE document_id=1),
        'retain cancelled history and release the replacement after full credit';
    ASSERT (SELECT document_id=2 FROM finance_receivables_sale_invoices WHERE tenant_id=2);
    INSERT INTO finance_receivables_documents VALUES (1,1,5,'issued',NULL,NULL,106,NULL);
    INSERT INTO finance_receivables_sales_deliveries VALUES (1,1,9,5);
    ASSERT (SELECT array_agg(document_id)=ARRAY[5]::bigint[]
            FROM finance_receivables_sale_invoices WHERE tenant_id=1 AND order_id=9);
    INSERT INTO finance_receivables_documents VALUES (2,2,6,'issued',NULL,NULL,106,2);
    ASSERT (SELECT document_id=2 FROM finance_receivables_sale_invoices WHERE tenant_id=2),
        'full credit without cancellation must not re-bill the same order';
END $$;
ROLLBACK;
