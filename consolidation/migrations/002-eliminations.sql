-- Elimination entries for a consolidation group: one adjustment book owned by
-- the group's adjustment company, the elimination templates kept per group,
-- and the entries prepared from them. An entry is never edited or deleted once
-- it exists: it is prepared, posted by a second person, and corrected by a
-- reversing entry.

-- The adjustment book: one per group, owned by the member flagged as the
-- group's adjustment company when it opens. Its currency and decimal places
-- are the adjustment company's ledger book's.
CREATE TABLE finance_consolidation_books (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  group_id bigint NOT NULL,
  company_id bigint NOT NULL,
  name varchar(120) NOT NULL CHECK (btrim(name) <> ''),
  currency_code varchar(3) NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
  minor_units smallint NOT NULL CHECK (minor_units BETWEEN 0 AND 4),
  created_by_user_id bigint NOT NULL CHECK (created_by_user_id > 0),
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL,
  UNIQUE (tenant_id, id),
  UNIQUE (tenant_id, group_id),
  FOREIGN KEY (tenant_id, group_id)
    REFERENCES finance_consolidation_groups (tenant_id, id) ON DELETE CASCADE,
  FOREIGN KEY (tenant_id, company_id)
    REFERENCES companies (tenant_id, id) ON DELETE RESTRICT
);

-- One template per elimination category, kept per group and editable there.
CREATE TABLE finance_consolidation_templates (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  book_id bigint NOT NULL,
  code varchar(40) NOT NULL CHECK (btrim(code) <> ''),
  name varchar(120) NOT NULL CHECK (btrim(name) <> ''),
  active boolean NOT NULL DEFAULT true,
  created_by_user_id bigint NOT NULL CHECK (created_by_user_id > 0),
  created_by_impersonator_id bigint,
  created_at timestamptz NOT NULL,
  updated_by_user_id bigint NOT NULL CHECK (updated_by_user_id > 0),
  updated_by_impersonator_id bigint,
  updated_at timestamptz NOT NULL,
  UNIQUE (tenant_id, id),
  UNIQUE (book_id, code),
  FOREIGN KEY (tenant_id, book_id)
    REFERENCES finance_consolidation_books (tenant_id, id) ON DELETE CASCADE
);

-- The account pairs a template prefills: an account code and the side of the
-- elimination line. The code names an account in every member's own chart.
CREATE TABLE finance_consolidation_template_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  template_id bigint NOT NULL,
  position integer NOT NULL CHECK (position > 0),
  account_code varchar(40) NOT NULL CHECK (btrim(account_code) <> ''),
  side varchar(6) NOT NULL CHECK (side IN ('debit', 'credit')),
  UNIQUE (tenant_id, id),
  UNIQUE (template_id, position),
  FOREIGN KEY (tenant_id, template_id)
    REFERENCES finance_consolidation_templates (tenant_id, id) ON DELETE CASCADE
);

-- One elimination entry: prepared by one person, posted by another, then
-- either discarded by an approver with a reason or reversed by a reversing
-- entry of its own. The original is never deleted.
CREATE TABLE finance_consolidation_entries (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  book_id bigint NOT NULL,
  template_id bigint,
  period date NOT NULL CHECK (period = date_trunc('month', period)::date),
  description varchar(240) NOT NULL CHECK (btrim(description) <> ''),
  status varchar(10) NOT NULL CHECK (status IN ('prepared', 'posted', 'reversed', 'discarded')),
  reversal_of_entry_id bigint,
  reversed_by_entry_id bigint,
  reject_reason varchar(240),
  rejected_by_user_id bigint,
  rejected_by_impersonator_id bigint,
  rejected_at timestamptz,
  prepared_by_user_id bigint NOT NULL CHECK (prepared_by_user_id > 0),
  prepared_by_impersonator_id bigint,
  prepared_at timestamptz NOT NULL,
  posted_by_user_id bigint,
  posted_by_impersonator_id bigint,
  posted_at timestamptz,
  UNIQUE (tenant_id, id),
  FOREIGN KEY (tenant_id, book_id)
    REFERENCES finance_consolidation_books (tenant_id, id) ON DELETE CASCADE,
  FOREIGN KEY (tenant_id, template_id)
    REFERENCES finance_consolidation_templates (tenant_id, id) ON DELETE RESTRICT,
  FOREIGN KEY (tenant_id, reversal_of_entry_id)
    REFERENCES finance_consolidation_entries (tenant_id, id) ON DELETE RESTRICT,
  FOREIGN KEY (tenant_id, reversed_by_entry_id)
    REFERENCES finance_consolidation_entries (tenant_id, id) ON DELETE RESTRICT,
  CHECK (status IN ('prepared', 'discarded') OR posted_by_user_id IS NOT NULL),
  CHECK (status IN ('prepared', 'discarded') OR posted_at IS NOT NULL),
  CHECK ((status = 'reversed') = (reversed_by_entry_id IS NOT NULL)),
  CHECK ((status = 'discarded') = (reject_reason IS NOT NULL)),
  CHECK (status <> 'discarded' OR (rejected_by_user_id IS NOT NULL AND rejected_at IS NOT NULL)),
  CHECK ((reversal_of_entry_id IS NULL) OR (template_id IS NULL)),
  CHECK (reversal_of_entry_id IS NULL OR reversal_of_entry_id <> id),
  CHECK (reversed_by_entry_id IS NULL OR reversed_by_entry_id <> id)
);

-- A template runs at most once per month in a book. A discarded entry frees
-- the month for a corrected one, and a reversed original is kept but no
-- longer occupies it; the reversing entry carries no template.
CREATE UNIQUE INDEX finance_consolidation_entry_month
  ON finance_consolidation_entries (book_id, template_id, period)
  WHERE template_id IS NOT NULL AND reversal_of_entry_id IS NULL
    AND status NOT IN ('reversed', 'discarded');

CREATE INDEX finance_consolidation_entries_period
  ON finance_consolidation_entries (tenant_id, book_id, period, id);

-- A line of an entry: the account pair's account and side, its amount, and the
-- member company it eliminates against.
CREATE TABLE finance_consolidation_entry_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  entry_id bigint NOT NULL,
  position integer NOT NULL CHECK (position > 0),
  account_code varchar(40) NOT NULL CHECK (btrim(account_code) <> ''),
  side varchar(6) NOT NULL CHECK (side IN ('debit', 'credit')),
  amount numeric(20, 4) NOT NULL CHECK (amount > 0),
  counterpart_member_id bigint NOT NULL,
  -- The template line this line came from, kept for a repeat to follow the
  -- current template; null once that line is removed.
  template_line_id bigint,
  UNIQUE (tenant_id, id),
  UNIQUE (entry_id, position),
  FOREIGN KEY (tenant_id, entry_id)
    REFERENCES finance_consolidation_entries (tenant_id, id) ON DELETE CASCADE,
  FOREIGN KEY (tenant_id, counterpart_member_id)
    REFERENCES finance_consolidation_members (tenant_id, id) ON DELETE RESTRICT,
  FOREIGN KEY (template_line_id)
    REFERENCES finance_consolidation_template_lines (id) ON DELETE SET NULL
);

CREATE INDEX finance_consolidation_entry_lines_counterpart
  ON finance_consolidation_entry_lines (tenant_id, counterpart_member_id);
