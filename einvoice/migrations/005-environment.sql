-- Before issue there is no document row yet. Use the environment of the
-- reviewed draft. For existing links the immutable document supplies it,
-- including on retries after the company has switched environments.
CREATE FUNCTION finance_einvoice_standing_source_link(
  link finance_einvoice_source_links, document bigint, target_environment text
) RETURNS bigint
LANGUAGE sql STABLE AS $$
  SELECT other.document_id
  FROM finance_einvoice_source_links other
  JOIN finance_einvoice_documents d
    ON d.id = other.document_id AND d.company_id = other.company_id
   AND d.tenant_id = other.tenant_id AND d.environment = target_environment
  WHERE other.tenant_id = link.tenant_id
    AND other.company_id = link.company_id
    AND other.source_module = link.source_module
    AND other.source_record = link.source_record
    AND other.document_id <> document
    AND (
      (SELECT e.event FROM finance_einvoice_status_events e
       WHERE e.document_id = other.document_id
         AND e.event IN ('issued', 'submitted', 'refused', 'valid', 'invalid', 'cancelled',
                         'rejected', 'consolidated', 'released')
       ORDER BY e.sequence DESC LIMIT 1) IN ('submitted', 'valid', 'rejected', 'consolidated')
      OR EXISTS (
        SELECT 1 FROM finance_einvoice_submissions s
        WHERE s.document_id = other.document_id
          AND s.recorded_at > (
            SELECT e.recorded_at FROM finance_einvoice_status_events e
            WHERE e.document_id = other.document_id
              AND e.event IN ('issued', 'submitted', 'refused', 'valid', 'invalid', 'cancelled',
                              'rejected', 'consolidated', 'released')
            ORDER BY e.sequence DESC LIMIT 1)))
    AND NOT EXISTS (
      SELECT 1 FROM finance_einvoice_consolidated_sources c
      WHERE c.document_id = document AND c.source_document_id = other.document_id)
  ORDER BY other.document_id
  LIMIT 1
$$;

-- Both insert triggers from 003 and the submission preflight call this form.
CREATE OR REPLACE FUNCTION finance_einvoice_standing_source_link(
  link finance_einvoice_source_links, document bigint
) RETURNS bigint
LANGUAGE sql STABLE AS $$
  SELECT finance_einvoice_standing_source_link(link, document, d.environment)
  FROM finance_einvoice_documents d
  WHERE d.id = document AND d.company_id = link.company_id AND d.tenant_id = link.tenant_id
$$;
