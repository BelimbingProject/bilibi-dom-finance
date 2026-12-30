//! The conversion review's list of imported SST and payroll filings.
use super::*;

impl State {
    /// The imported SST and payroll schedules in this report, each opening
    /// the schedule that keeps its evidence.
    pub(super) fn filings(&mut self) -> Result<Html> {
        let content = if self.id.is_some() {
            &self.document["report"]["content"]
        } else {
            &self.document
        };
        let Some(filings) = content["sources"]
            .as_object()
            .map(crate::imported_filings::read)
            .filter(|filings| !filings.is_empty())
        else {
            return Ok(Html::EMPTY);
        };
        self.filing_columns.load(&filings, |f| f.id.to_string());
        let day = bilibi_finance_ledger::dates::display_text;
        let mut rows = Vec::new();
        for f in &filings {
            let name = if f.kind == "sst" {
                "SST return"
            } else {
                "Payroll remittance"
            };
            let (status, tone) = if f.verified {
                (
                    format!("Verified {}", f.status()),
                    bilibi_ui::BadgeKind::Success,
                )
            } else {
                (
                    format!("Reported {} by source", f.status()),
                    bilibi_ui::BadgeKind::Warning,
                )
            };
            rows.push(
                FlexRow::new(f.id.to_string())
                    .slot(
                        "schedule",
                        render(ReportLink {
                            href: &format!("/finance/reports/source-periods/{}/{}", f.kind, f.id),
                            label: &format!("{name} {}", f.source_reference),
                        })?,
                    )
                    .cell(
                        "period",
                        Cell::text(format!("{} – {}", day(&f.period_start), day(&f.period_end))),
                    )
                    .cell("status", Cell::text(&status))
                    .slot("status", bilibi_ui::status_badge(tone, &status)),
            );
        }
        let mut table = FlexTable::new(
            "conversion-filings",
            self.filing_columns.flex_columns(),
            rows,
        )
        .phone_columns(&["schedule", "status", "period"]);
        table.caption = "Imported SST and payroll filings";
        table.zoom = self.filing_columns.zoom;
        table.suggestions = self.filing_columns.flex_suggestions();
        render(Card {
            id: "conversion-filings-card",
            title: "Imported SST and payroll filings",
            body: render(table)?,
            ..Card::default()
        })
    }
}
