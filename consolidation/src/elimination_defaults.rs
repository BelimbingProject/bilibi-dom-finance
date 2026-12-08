//! The elimination categories a new adjustment book starts with, from the
//! SBG AX chart of accounts (the report's sections 15.3.3 and 15.3.4). They
//! are data, not rules: every group edits its own copy, because a chart of
//! accounts is a company's data.

use crate::LineSide;

/// One prefilled template.
pub(crate) struct DefaultTemplate {
    pub code: &'static str,
    pub name: &'static str,
    /// Whether this category usually eliminates a member's account balance, so
    /// a line may leave its amount blank and take the balance.
    pub pull_balances: bool,
    pub lines: &'static [(&'static str, LineSide)],
}

const DEBIT: LineSide = LineSide::Debit;
const CREDIT: LineSide = LineSide::Credit;

/// Nine categories: the seven the SBG adjustment company actually posts, plus
/// the intercompany balance and sales categories of the abandoned standard
/// rules. Residential rental is part of the rental category.
pub(crate) const TEMPLATES: [DefaultTemplate; 9] = [
    DefaultTemplate {
        code: "rental",
        name: "Intercompany rental",
        pull_balances: true,
        lines: &[
            ("63301000", DEBIT),
            ("57102001", CREDIT),
            ("73202001", CREDIT),
            ("63401000", DEBIT),
            ("73102510", CREDIT),
        ],
    },
    DefaultTemplate {
        code: "land_rental",
        name: "Intercompany land rental",
        pull_balances: true,
        lines: &[("63501000", DEBIT), ("10121000", CREDIT)],
    },
    DefaultTemplate {
        code: "accounting_fee",
        name: "Intercompany accounting fee",
        pull_balances: true,
        lines: &[("63101000", DEBIT), ("73803500", CREDIT)],
    },
    DefaultTemplate {
        code: "dividend",
        name: "Intercompany dividend",
        pull_balances: true,
        lines: &[
            ("65101000", DEBIT),
            ("95101000", CREDIT),
            ("30501000", DEBIT),
            ("15801000", CREDIT),
        ],
    },
    DefaultTemplate {
        code: "investment_capital",
        name: "Investment in subsidiary against share capital",
        pull_balances: false,
        lines: &[("20101000", DEBIT), ("10201000", CREDIT)],
    },
    DefaultTemplate {
        code: "non_controlling_interest",
        name: "Non-controlling interest",
        pull_balances: false,
        lines: &[("92101000", DEBIT), ("25101000", CREDIT)],
    },
    DefaultTemplate {
        code: "associate",
        name: "Associate (equity method)",
        pull_balances: false,
        lines: &[("90001000", DEBIT), ("10201010", CREDIT)],
    },
    DefaultTemplate {
        code: "amount_due",
        name: "Intercompany amount due from/(to)",
        pull_balances: true,
        lines: &[("15203000", DEBIT), ("15301500", CREDIT)],
    },
    DefaultTemplate {
        code: "sales_purchases",
        name: "Intercompany sales and cost of sales/purchases",
        pull_balances: true,
        lines: &[
            ("40102000", DEBIT),
            ("40801000", CREDIT),
            ("40802000", CREDIT),
            ("51101010", CREDIT),
        ],
    },
];
