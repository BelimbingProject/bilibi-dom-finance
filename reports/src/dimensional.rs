//! Profit and loss narrowed to some values of an analytical dimension and
//! split into a column per value. The ledger sums the lines (a line with no
//! value is its own "No value" column), so the columns of a breakdown add up
//! to its total and the total of a narrowed read is the unnarrowed figure's
//! share the filter kept.
use crate::{
    authorize, flow, periods_checked, statement, Column, Period, ProfitAndLoss, Reports, Result,
    VIEW,
};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::DimensionView;
use bilibi_tenancy::Scope;

impl Reports {
    /// [`Reports::profit_and_loss`] narrowed and split by `view`
    /// (`finance.ledger.view`). A breakdown takes exactly one period: its
    /// columns are the total, then one per value used and one for no value
    /// (`Header::dimensions` names them). Without a breakdown every period is
    /// narrowed the same way and the comparison columns stay.
    pub async fn profit_and_loss_by_dimension(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through_entry_number: Option<i64>,
        view: &DimensionView,
    ) -> Result<ProfitAndLoss> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        self.profit_and_loss_view(
            &**client,
            scope,
            company_id,
            periods,
            through_entry_number,
            view,
        )
        .await
    }

    pub(crate) async fn profit_and_loss_view(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through: Option<i64>,
        view: &DimensionView,
    ) -> Result<ProfitAndLoss> {
        let periods = periods_checked(periods)?;
        let read = self
            .read_view(
                client,
                scope,
                company_id,
                periods.iter().map(|p| flow(*p)).collect(),
                through,
                Some(view),
            )
            .await?;
        let arranged = read.arrange("profit_and_loss");
        let (groups, net_income) = statement::profit_and_loss(
            &read.accounts,
            &arranged.sections,
            &arranged.membership,
            &read.columns,
        );
        let mut columns: Vec<Column> = periods
            .iter()
            .map(|p| Column::Period {
                from: p.from,
                to: p.to,
            })
            .collect();
        if let Some(note) = &read.dimensions {
            let first = periods[0];
            columns.extend((0..note.columns.len()).map(|slot| Column::Slice {
                from: first.from,
                to: first.to,
                slot,
            }));
        }
        Ok(ProfitAndLoss {
            header: read.header(columns),
            unmatched_codes: arranged.unmatched.clone(),
            groups,
            net_income,
            ratios: Vec::new(),
        })
    }
}
