-- Counter retry may clear the link to a discarded draft before preparing its
-- replacement. The source facts and every live document link stay permanent.
CREATE OR REPLACE FUNCTION finance_receivables_guard_sales_delivery()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
       OR NEW.delivery_id <> OLD.delivery_id OR NEW.delivery_number <> OLD.delivery_number
       OR NEW.order_id <> OLD.order_id OR NEW.order_number <> OLD.order_number
       OR NEW.order_revision <> OLD.order_revision OR NEW.facts <> OLD.facts
       OR NEW.part_count <> OLD.part_count OR NEW.issue_date <> OLD.issue_date
       OR (OLD.document_id IS NOT NULL AND NEW.document_id IS DISTINCT FROM OLD.document_id
           AND NOT (NEW.document_id IS NULL AND EXISTS (
               SELECT 1 FROM finance_receivables_documents d
               WHERE d.tenant_id = OLD.tenant_id AND d.company_id = OLD.company_id
                 AND d.id = OLD.document_id AND d.status = 'discarded'
           )))
       OR NEW.revision < OLD.revision THEN
        RAISE EXCEPTION 'sales delivery source is permanent' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION finance_receivables_guard_sales_return()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
       OR NEW.return_id <> OLD.return_id OR NEW.return_number <> OLD.return_number
       OR NEW.order_id <> OLD.order_id OR NEW.order_number <> OLD.order_number
       OR NEW.order_revision <> OLD.order_revision OR NEW.facts <> OLD.facts
       OR NEW.part_count <> OLD.part_count OR NEW.issue_date <> OLD.issue_date
       OR (OLD.document_id IS NOT NULL AND NEW.document_id IS DISTINCT FROM OLD.document_id
           AND NOT (NEW.document_id IS NULL AND EXISTS (
               SELECT 1 FROM finance_receivables_documents d
               WHERE d.tenant_id = OLD.tenant_id AND d.company_id = OLD.company_id
                 AND d.id = OLD.document_id AND d.status = 'discarded'
           )))
       OR NEW.revision < OLD.revision THEN
        RAISE EXCEPTION 'sales return source is permanent' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END $$;
