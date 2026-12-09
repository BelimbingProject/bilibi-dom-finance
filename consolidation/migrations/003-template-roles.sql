-- What each template line stands for in the intercompany check: one company's
-- income or expense, or its receivable or payable. A line that is not a pair
-- account (equity, investment, tax) is 'other' and stays out of the pair table.
-- Existing books are converted by matching their template code and account
-- code to the nine default templates; an edited line keeps 'other' until a
-- person sets its role.
ALTER TABLE finance_consolidation_template_lines
  ADD COLUMN role varchar(12) NOT NULL DEFAULT 'other'
  CHECK (role IN ('income', 'expense', 'receivable', 'payable', 'other'));

UPDATE finance_consolidation_template_lines l
SET role = v.role
FROM finance_consolidation_templates t,
  (VALUES
    ('rental', '63301000', 'income'),
    ('rental', '57102001', 'expense'),
    ('rental', '73202001', 'expense'),
    ('rental', '63401000', 'income'),
    ('rental', '73102510', 'expense'),
    ('land_rental', '63501000', 'income'),
    ('accounting_fee', '63101000', 'income'),
    ('accounting_fee', '73803500', 'expense'),
    ('dividend', '65101000', 'income'),
    ('dividend', '30501000', 'payable'),
    ('dividend', '15801000', 'receivable'),
    ('amount_due', '15203000', 'receivable'),
    ('amount_due', '15204000', 'receivable'),
    ('amount_due', '15205000', 'receivable'),
    ('amount_due', '15202500', 'receivable'),
    ('amount_due', '15301500', 'payable'),
    ('amount_due', '15302000', 'payable'),
    ('amount_due', '15302100', 'payable'),
    ('amount_due', '15302010', 'payable'),
    ('sales_purchases', '40102000', 'income'),
    ('sales_purchases', '40801000', 'expense'),
    ('sales_purchases', '40802000', 'expense'),
    ('sales_purchases', '51101010', 'expense')
  ) AS v(template_code, account_code, role)
WHERE l.template_id = t.id
  AND t.code = v.template_code
  AND l.account_code = v.account_code;
