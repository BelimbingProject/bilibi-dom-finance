-- finance/attachments 002: expiring staged uploads for AI Connect attach and
-- draft-bill receipt capture, plus a lookup index for standing SHA-256
-- deduplication per record.
--
-- Staged uploads point to ordinary expiring documents in Base Artifacts
-- (never records-grade retained). A successful commit promotes the artifact to
-- statutory retention in the same audited transaction and removes its staging
-- row; abandoned or rolled-back commits expire and are purged by the scheduled
-- sweep.

CREATE TABLE finance_attachments_staged (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  uploaded_by_user_id bigint NOT NULL,
  source varchar(100) NOT NULL,
  target_key varchar(160) NOT NULL,
  request_key varchar(160) NOT NULL,
  slot_index integer NOT NULL,
  document_date date NOT NULL,
  artifact_id uuid NOT NULL,
  file_name varchar(255) NOT NULL,
  content_type varchar(255) NOT NULL,
  byte_size bigint NOT NULL,
  sha256 varchar(64) NOT NULL,
  retention_years integer NOT NULL,
  retain_until timestamptz NOT NULL,
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  CONSTRAINT finance_attachments_staged_source CHECK (btrim(source) <> ''),
  CONSTRAINT finance_attachments_staged_target_key CHECK (btrim(target_key) <> ''),
  CONSTRAINT finance_attachments_staged_request_key CHECK (btrim(request_key) <> ''),
  CONSTRAINT finance_attachments_staged_slot CHECK (slot_index >= 0 AND slot_index < 100),
  CONSTRAINT finance_attachments_staged_file_name CHECK (btrim(file_name) <> ''),
  CONSTRAINT finance_attachments_staged_byte_size CHECK (byte_size > 0),
  CONSTRAINT finance_attachments_staged_sha256 CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  CONSTRAINT finance_attachments_staged_retention_years CHECK (retention_years > 0)
);

CREATE UNIQUE INDEX finance_attachments_staged_request_unique
  ON finance_attachments_staged (tenant_id, company_id, uploaded_by_user_id, source, target_key, request_key, slot_index);
CREATE UNIQUE INDEX finance_attachments_staged_artifact_unique
  ON finance_attachments_staged (artifact_id);
CREATE INDEX finance_attachments_staged_expiry_index
  ON finance_attachments_staged (tenant_id, expires_at);
CREATE INDEX finance_attachments_staged_tenant_user_index
  ON finance_attachments_staged (tenant_id, uploaded_by_user_id, expires_at);

CREATE INDEX finance_attachments_standing_sha256_index
  ON finance_attachments (tenant_id, company_id, source, document_id, sha256);
