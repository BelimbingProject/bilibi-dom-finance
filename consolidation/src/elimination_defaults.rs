//! The elimination categories a new adjustment book starts with, from the
//! SBG AX chart of accounts (the report's sections 15.3.3 and 15.3.4). They
//! are data, not rules: every group edits its own copy, because a chart of
//! accounts is a company's data.

use crate::LineSide;

/// One prefilled template.
pub(crate) struct DefaultTemplate {
    pub code: &'static str,
    pub name: &'static str,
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
        lines: &[("63501000", DEBIT), ("10121000", CREDIT)],
    },
    DefaultTemplate {
        code: "accounting_fee",
        name: "Intercompany accounting fee",
        lines: &[("63101000", DEBIT), ("73803500", CREDIT)],
    },
    DefaultTemplate {
        code: "dividend",
        name: "Intercompany dividend",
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
        lines: &[("20101000", DEBIT), ("10201000", CREDIT)],
    },
    DefaultTemplate {
        code: "non_controlling_interest",
        name: "Non-controlling interest",
        lines: &[("92101000", DEBIT), ("25101000", CREDIT)],
    },
    DefaultTemplate {
        code: "associate",
        name: "Associate (equity method)",
        lines: &[("90001000", DEBIT), ("10201010", CREDIT)],
    },
    DefaultTemplate {
        code: "amount_due",
        name: "Intercompany amount due from/(to)",
        lines: &[
            ("15203000", CREDIT),
            ("15204000", CREDIT),
            ("15205000", CREDIT),
            ("15202500", CREDIT),
            ("15301500", DEBIT),
            ("15302000", DEBIT),
            ("15302100", DEBIT),
            ("15302010", DEBIT),
        ],
    },
    DefaultTemplate {
        code: "sales_purchases",
        name: "Intercompany sales and cost of sales/purchases",
        lines: &[
            ("40102000", DEBIT),
            ("40801000", CREDIT),
            ("40802000", CREDIT),
            ("51101010", CREDIT),
        ],
    },
];
