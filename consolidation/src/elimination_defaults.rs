//! New adjustment books copy these templates. Each group can change the
//! example account codes to match its chart.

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

/// The rental category includes residential rental.
pub(crate) const TEMPLATES: [DefaultTemplate; 9] = [
    DefaultTemplate {
        code: "rental",
        name: "Intercompany rental",
        lines: &[
            ("4530", DEBIT, INCOME),
            ("5410", CREDIT, EXPENSE),
            ("6210", CREDIT, EXPENSE),
            ("4531", DEBIT, INCOME),
            ("6211", CREDIT, EXPENSE),
        ],
    },
    DefaultTemplate {
        code: "land_rental",
        name: "Intercompany land rental",
        lines: &[("4532", DEBIT, INCOME), ("1260", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "accounting_fee",
        name: "Intercompany accounting fee",
        lines: &[("4210", DEBIT, INCOME), ("6310", CREDIT, EXPENSE)],
    },
    DefaultTemplate {
        code: "dividend",
        name: "Intercompany dividend",
        lines: &[
            ("4540", DEBIT, INCOME),
            ("3300", CREDIT, OTHER),
            ("2135", DEBIT, PAYABLE),
            ("1180", CREDIT, RECEIVABLE),
        ],
    },
    DefaultTemplate {
        code: "investment_capital",
        name: "Investment in subsidiary against share capital",
        lines: &[("3100", DEBIT, OTHER), ("1270", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "non_controlling_interest",
        name: "Non-controlling interest",
        lines: &[("3400", DEBIT, OTHER), ("3410", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "associate",
        name: "Associate (equity method)",
        lines: &[("4550", DEBIT, OTHER), ("1271", CREDIT, OTHER)],
    },
    DefaultTemplate {
        code: "amount_due",
        name: "Intercompany amount due from/(to)",
        lines: &[
            ("1131", CREDIT, RECEIVABLE),
            ("1132", CREDIT, RECEIVABLE),
            ("1133", CREDIT, RECEIVABLE),
            ("1134", CREDIT, RECEIVABLE),
            ("2111", DEBIT, PAYABLE),
            ("2112", DEBIT, PAYABLE),
            ("2113", DEBIT, PAYABLE),
            ("2114", DEBIT, PAYABLE),
        ],
    },
    DefaultTemplate {
        code: "sales_purchases",
        name: "Intercompany sales and cost of sales/purchases",
        lines: &[
            ("4110", DEBIT, INCOME),
            ("5110", CREDIT, EXPENSE),
            ("5120", CREDIT, EXPENSE),
            ("5130", CREDIT, EXPENSE),
        ],
    },
];
