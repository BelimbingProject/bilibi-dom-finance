//! The elimination categories a new adjustment book starts with, from the
//! SBG AX chart of accounts (the report's sections 15.3.3 and 15.3.4). They
//! are data, not rules: every group edits its own copy, because a chart of
//! accounts is a company's data.

use crate::{LineRole, LineSide};

/// One prefilled template.
pub(crate) struct DefaultTemplate {
    pub code: &'static str,
    pub name: &'static str,
    pub lines: &'static [(&'static str, LineSide, LineRole)],
}

const DEBIT: LineSide = LineSide::Debit;
const CREDIT: LineSide = LineSide::Credit;
const INCOME: LineRole = LineRole::Income;
const EXPENSE: LineRole = LineRole::Expense;
const RECEIVABLE: LineRole = LineRole::Receivable;
const PAYABLE: LineRole = LineRole::Payable;
const OTHER: LineRole = LineRole::Other;

/// Nine categories: the seven the SBG adjustment company actually posts, plus
/// the intercompany balance and sales categories of the abandoned standard
/// rules. Residential rental is part of the rental category.
pub(crate) const TEMPLATES: [DefaultTemplate; 9] = [
    DefaultTemplate {
        code: "rental",
        name: "Intercompany rental",
        lines: &[
            ("63301000", DEBIT, INCOME),
            ("57102001", CREDIT, EXPENSE),
            ("73202001", CREDIT, EXPENSE),
            ("63401000", DEBIT, INCOME),
            ("73102510", CREDIT, EXPENSE),
        ],
    },
    DefaultTemplate {
        code: "land_rental",
        name: "Intercompany land rental",
        lines: &[("63501000", DEBIT, INCOME), ("10121000", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "accounting_fee",
        name: "Intercompany accounting fee",
        lines: &[("63101000", DEBIT, INCOME), ("73803500", CREDIT, EXPENSE)],
    },
    DefaultTemplate {
        code: "dividend",
        name: "Intercompany dividend",
        lines: &[
            ("65101000", DEBIT, INCOME),
            ("95101000", CREDIT, OTHER),
            ("30501000", DEBIT, PAYABLE),
            ("15801000", CREDIT, RECEIVABLE),
        ],
    },
    DefaultTemplate {
        code: "investment_capital",
        name: "Investment in subsidiary against share capital",
        lines: &[("20101000", DEBIT, OTHER), ("10201000", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "non_controlling_interest",
        name: "Non-controlling interest",
        lines: &[("92101000", DEBIT, OTHER), ("25101000", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "associate",
        name: "Associate (equity method)",
        lines: &[("90001000", DEBIT, OTHER), ("10201010", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "amount_due",
        name: "Intercompany amount due from/(to)",
        lines: &[
            ("15203000", CREDIT, RECEIVABLE),
            ("15204000", CREDIT, RECEIVABLE),
            ("15205000", CREDIT, RECEIVABLE),
            ("15202500", CREDIT, RECEIVABLE),
            ("15301500", DEBIT, PAYABLE),
            ("15302000", DEBIT, PAYABLE),
            ("15302100", DEBIT, PAYABLE),
            ("15302010", DEBIT, PAYABLE),
        ],
    },
    DefaultTemplate {
        code: "sales_purchases",
        name: "Intercompany sales and cost of sales/purchases",
        lines: &[
            ("40102000", DEBIT, INCOME),
            ("40801000", CREDIT, EXPENSE),
            ("40802000", CREDIT, EXPENSE),
            ("51101010", CREDIT, EXPENSE),
        ],
    },
];
