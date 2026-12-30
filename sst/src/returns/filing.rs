//! The filing acknowledgement of a finalised return: what the filer got back
//! after filing it (`finance.sst.filing.record`). Each finalised version is
//! its own return, so a record names the exact version filed. Records are only
//! added: a correction is a new one and the earlier ones stay as proof.
use super::rows::load;
use super::types::*;
use super::*;

/// What records a filing: whether it was filed as the `original` or an
/// `amendment`, the date it was filed (`YYYY-MM-DD`, not after today) and the
/// acknowledgement number.
#[derive(Clone, Debug, Default)]
pub struct FilingInput {
    pub filed_as: Option<String>,
    pub filed_on: Option<String>,
    pub acknowledgement: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FiledAs {
    Original,
    Amendment,
}
impl FiledAs {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Amendment => "amendment",
        }
    }
    fn parse(text: &str) -> Option<Self> {
        [Self::Original, Self::Amendment]
            .into_iter()
            .find(|f| f.as_str() == text)
    }
}

/// One recorded acknowledgement, with the number and version of the return it
/// was recorded against.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Filing {
    pub id: i64,
    pub filing_number: i64,
    pub return_id: i64,
    pub return_number: i64,
    pub version: i64,
    pub filed_as: FiledAs,
    #[serde(serialize_with = "super::types::as_text")]
    pub filed_on: Date,
    pub acknowledgement: String,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
}

/// A [`FilingInput`] that passed its checks.
#[derive(Clone, Debug)]
pub(crate) struct ValidFiling {
    pub filed_as: FiledAs,
    pub filed_on: Date,
    pub acknowledgement: String,
}

fn validate(input: &FilingInput, today: Date) -> Result<ValidFiling> {
    let mut errors = Vec::new();
    let filed_as = input.filed_as.as_deref().and_then(FiledAs::parse);
    if filed_as.is_none() {
        errors.push(FieldError::new("filed_as", "choose original or amendment"));
    }
    let filed_on = match bilibi_ui::params::blank_to_none(input.filed_on.as_deref()) {
        None => Err("can't be blank"),
        Some(text) => match text.parse::<Date>() {
            Err(_) => Err("is not a date"),
            Ok(date) if date > today => Err("can't be after today"),
            Ok(date) => Ok(date),
        },
    };
    if let Err(message) = filed_on {
        errors.push(FieldError::new("filed_on", message));
    }
    let acknowledgement = bilibi_ui::params::blank_to_none(input.acknowledgement.as_deref());
    match &acknowledgement {
        None => errors.push(FieldError::new("acknowledgement", "can't be blank")),
        Some(text) if text.chars().count() > 100 => errors.push(FieldError::new(
            "acknowledgement",
            "should be at most 100 character(s)",
        )),
        Some(_) => {}
    }
    match (filed_as, filed_on, acknowledgement) {
        (Some(filed_as), Ok(filed_on), Some(acknowledgement)) if errors.is_empty() => {
            Ok(ValidFiling {
                filed_as,
                filed_on,
                acknowledgement,
            })
        }
        _ => Err(SstError::Invalid(errors)),
    }
}

/// The acknowledgements of the return `id` and of the versions it amends,
/// newest first.
pub(super) async fn filings(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> bilibi_database::Result<Vec<Filing>> {
    let sql = format!(
        "WITH RECURSIVE versions AS (SELECT id,return_number,amends_return_id FROM finance_sst_returns WHERE tenant_id=$1 AND company_id=$2 AND id=$3 UNION ALL SELECT r.id,r.return_number,r.amends_return_id FROM finance_sst_returns r JOIN versions v ON r.id=v.amends_return_id WHERE r.tenant_id=$1 AND r.company_id=$2) SELECT f.id,f.filing_number,f.return_id,v.return_number,e.version::bigint,f.filed_as,f.filed_on::text,f.acknowledgement,f.recorded_by_user_id,f.recorded_by_impersonator_id,{} FROM finance_sst_return_filings f JOIN versions v ON v.id=f.return_id JOIN finance_sst_return_events e ON e.return_id=f.return_id AND e.company_id=f.company_id AND e.action='finalised' WHERE f.tenant_id=$1 AND f.company_id=$2 ORDER BY f.filing_number DESC",
        store::stamp("f.recorded_at")
    );
    c.query(&sql, &[&tenant, &company, &id])
        .await?
        .iter()
        .map(|r| {
            Ok(Filing {
                id: r.get(0),
                filing_number: r.get(1),
                return_id: r.get(2),
                return_number: r.get(3),
                version: r.get(4),
                filed_as: FiledAs::parse(r.get(5)).ok_or(Error::Invalid)?,
                filed_on: store::date(r.get(6))?,
                acknowledgement: r.get(7),
                recorded_by_user_id: r.get(8),
                recorded_by_impersonator_id: r.get(9),
                recorded_at: r.get(10),
            })
        })
        .collect()
}

impl Sst {
    /// Records the acknowledgement of a finalised return
    /// (`finance.sst.returns.sst-finalise`). Any finalised version takes one,
    /// an amended one too, since it may have been filed before the amendment.
    /// Refusals: `ReturnNotFound`, `FilingNotFinalised`, and `Invalid` on
    /// `filed_as`, `filed_on` or `acknowledgement`.
    pub async fn record_filing(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        input: &FilingInput,
    ) -> Result<Filing> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, FINALISE_RETURNS, "finance.sst.record-filing")
            .await?;
        let (_, filing) = self
            .prepare_record_filing_on(tx.sql(), s, company, id, input, true)
            .await?;
        let recorded = self
            .record_filing_on(&mut tx, s, company, id, filing)
            .await?;
        tx.commit().await?;
        Ok(recorded)
    }

    pub(crate) async fn prepare_record_filing_on(
        &self,
        sql: &(impl GenericClient + Sync),
        s: &Scope,
        company: i64,
        id: i64,
        input: &FilingInput,
        can_read: bool,
    ) -> Result<(TaxReturn, ValidFiling)> {
        let filing = validate(input, crate::today(sql, s.tenant(), company).await?)?;
        let loaded = load(sql, s, company, id).await?;
        if loaded.status() != ReturnStatus::Finalised {
            return Err(if can_read {
                SstError::FilingNotFinalised
            } else {
                SstError::ReturnNotFound
            });
        }
        Ok((loaded.tax_return, filing))
    }

    pub(crate) async fn record_filing_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        filing: ValidFiling,
    ) -> Result<Filing> {
        let row = store::row(
            store::identity(s, company),
            json!({
                "return_id": id,
                "filed_as": filing.filed_as.as_str(),
                "filed_on": filing.filed_on.to_string(),
                "acknowledgement": filing.acknowledgement,
            }),
        );
        let recorded = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let (recorded, change) = store::insert(sql, Table::Filing, row).await?;
                    Ok((recorded, vec![change]))
                })
            })
            .await?;
        Ok(filings(tx.sql(), s.tenant(), company, id)
            .await?
            .into_iter()
            .find(|f| f.id == recorded)
            .ok_or(Error::Invalid)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn a_filing_needs_its_kind_a_date_up_to_today_and_the_acknowledgement() {
        let today = date(2026, 3, 31);
        let input = |filed_as: &str, filed_on: &str, acknowledgement: &str| FilingInput {
            filed_as: Some(filed_as.into()),
            filed_on: Some(filed_on.into()),
            acknowledgement: Some(acknowledgement.into()),
        };
        let kept = validate(&input("original", "2026-03-31", " ACK-1 "), today).unwrap();
        assert_eq!(kept.acknowledgement, "ACK-1");
        let fields = |input: FilingInput| match validate(&input, today) {
            Err(SstError::Invalid(errors)) => errors.iter().map(|e| e.field).collect::<Vec<_>>(),
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert_eq!(
            fields(FilingInput::default()),
            ["filed_as", "filed_on", "acknowledgement"]
        );
        assert_eq!(fields(input("original", "2026-04-01", "A")), ["filed_on"]);
        assert_eq!(fields(input("other", "31/3/2026", " ")).len(), 3);
        assert_eq!(
            fields(input("amendment", "2026-03-01", &"x".repeat(101))),
            ["acknowledgement"]
        );
    }
}
