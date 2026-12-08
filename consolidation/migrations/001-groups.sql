-- Consolidation groups and their member companies. A group belongs to the
-- tenant, not to one company: its members are companies of that tenant.
-- Ownership shares and methods are kept per member; the adjustment company is
-- one member flagged as such (the SBG SBCA shape), so a group has at most one.

CREATE TABLE finance_consolidation_groups (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  name varchar(120) NOT NULL CHECK (btrim(name) <> ''),
  parent_label varchar(120) NOT NULL CHECK (btrim(parent_label) <> ''),
  created_by_user_id bigint NOT NULL CHECK (created_by_user_id > 0),
  created_by_impersonator_id bigint,
  created_at timestamp(6) NOT NULL,
  UNIQUE (tenant_id, id)
);

-- A group name is unique in the tenant whatever its case.
CREATE UNIQUE INDEX finance_consolidation_group_name
  ON finance_consolidation_groups (tenant_id, lower(btrim(name)));

CREATE TABLE finance_consolidation_members (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  group_id bigint NOT NULL,
  company_id bigint NOT NULL,
  method varchar(10) NOT NULL CHECK (method IN ('full', 'equity')),
  share numeric(9, 4) NOT NULL CHECK (share > 0 AND share <= 100),
  effective_from date NOT NULL,
  adjustment boolean NOT NULL DEFAULT false,
  created_by_user_id bigint NOT NULL CHECK (created_by_user_id > 0),
  created_by_impersonator_id bigint,
  created_at timestamp(6) NOT NULL,
  updated_by_user_id bigint NOT NULL CHECK (updated_by_user_id > 0),
  updated_by_impersonator_id bigint,
  updated_at timestamp(6) NOT NULL,
  UNIQUE (tenant_id, id),
  UNIQUE (group_id, company_id),
  CHECK (method <> 'full' OR share = 100),
  CHECK (NOT adjustment OR method = 'full'),
  FOREIGN KEY (tenant_id, group_id)
    REFERENCES finance_consolidation_groups (tenant_id, id) ON DELETE CASCADE,
  FOREIGN KEY (tenant_id, company_id)
    REFERENCES companies (tenant_id, id) ON DELETE RESTRICT
);

-- One adjustment company per group: the member that holds eliminations and
-- group adjustments.
CREATE UNIQUE INDEX finance_consolidation_one_adjustment
  ON finance_consolidation_members (group_id)
  WHERE adjustment;

CREATE INDEX finance_consolidation_members_company
  ON finance_consolidation_members (tenant_id, company_id);
