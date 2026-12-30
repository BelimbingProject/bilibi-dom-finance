use super::rows::*;
use super::types::*;
use super::*;

impl Sst {
    /// The company's returns, oldest first, without figures; `tax_type`
    /// filters them and `limit` (1 to 500, default 100) and `after`, the
    /// last id already read, page them.
    pub async fn list_returns(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        tax_type: Option<TaxType>,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<Vec<TaxReturn>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let (limit, after) = page_options(limit, after)?;
        let tax_type = tax_type.map(TaxType::as_str);
        Ok(read_returns(
            &**c,
            s.tenant(),
            company,
            "AND ($3::text IS NULL OR r.tax_type=$3) AND r.id>$4 ORDER BY r.id LIMIT $5",
            &[&tax_type, &after, &limit],
        )
        .await?)
    }

    /// One return: its fields, status, events, registration version,
    /// adjustments and figures (see [`ReturnReport`]). An open return's
    /// figures are read now and need the receivables, payables and ledger
    /// view capabilities; a finalised one's snapshot needs only
    /// `finance.sst.view`.
    pub async fn get_return(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<ReturnReport> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let loaded = load(&**c, s, company, id).await?;
        self.report(db, s, company, loaded).await
    }

    async fn report(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        loaded: Loaded,
    ) -> Result<ReturnReport> {
        let c = db.get().await.map_err(Error::from)?;
        let tenant = s.tenant();
        let registration =
            registrations::get(&**c, tenant, company, loaded.tax_return.registration_id).await?;
        let period_ended = loaded.period_ended(crate::today(&**c, tenant, company).await?);
        let stored = if loaded.status() == ReturnStatus::Finalised {
            Some(snapshot(&**c, tenant, company, &loaded, registration.as_ref()).await?)
        } else {
            None
        };
        let amendment = match loaded.tax_return.amends_return_id {
            Some(amended) => {
                let amended = fetch(&**c, tenant, company, amended)
                    .await?
                    .ok_or(Error::Invalid)?;
                let previous = snapshot(&**c, tenant, company, &amended, None).await?;
                Some((amended.tax_return, previous))
            }
            None => None,
        };
        let (figures, posted_since) = match loaded.status() {
            ReturnStatus::Discarded => (None, None),
            ReturnStatus::Open => {
                let registration = registration.as_ref().ok_or(Error::Invalid)?;
                let standing = loaded.standing(i64::MAX);
                let figures = self
                    .compute(
                        db,
                        s,
                        company,
                        &loaded.period(),
                        registration,
                        &standing,
                        Pins::default(),
                    )
                    .await?;
                (Some(figures), None)
            }
            ReturnStatus::Finalised => {
                let stored = stored.ok_or(Error::Invalid)?;
                let posted_since = match registration.as_ref() {
                    Some(registration) => {
                        self.posted_since(db, s, company, &loaded, registration, &stored)
                            .await
                    }
                    None => None,
                };
                (Some(stored), posted_since)
            }
        };
        let amends = amendment.map(|(amended, previous)| Amends {
            return_id: amended.id,
            return_number: amended.return_number,
            version: amended.version,
            tax_payable: previous.tax_payable,
            boxes: figures
                .as_ref()
                .map(|f| box_differences(&f.boxes, &previous.boxes))
                .unwrap_or_default(),
        });
        let filings = super::filing::filings(&**c, tenant, company, loaded.tax_return.id).await?;
        Ok(ReturnReport {
            filings,
            registration_number: registration
                .as_ref()
                .and_then(|r| r.number(loaded.tax_return.tax_type))
                .map(str::to_owned),
            registration,
            adjustments: adjustment_views(&loaded.adjustments),
            period_ended,
            figures,
            posted_since,
            amends,
            tax_return: loaded.tax_return,
        })
    }

    /// What the documents dated in a finalised return's period show now,
    /// under the mappings and adjustments it was finalised with; `None` when
    /// the actor may not read them.
    async fn posted_since(
        &self,
        db: &bilibi_database::Db,
        s: &Scope,
        company: i64,
        loaded: &Loaded,
        registration: &Registration,
        stored: &Figures,
    ) -> Option<PostedSince> {
        let event = loaded.finalised()?;
        let standing = loaded.standing(event.through_adjustment_number?);
        let now = self
            .compute(
                db,
                s,
                company,
                &loaded.period(),
                registration,
                &standing,
                Pins {
                    through_entry_number: None,
                    through_mapping_number: event.through_mapping_number,
                },
            )
            .await
            .ok()?;
        Some(PostedSince {
            through_entry_number: now.through_entry_number,
            boxes: if now.through_entry_number == stored.through_entry_number {
                Vec::new()
            } else {
                box_differences(&now.boxes, &stored.boxes)
            },
        })
    }

    /// A finalised return's figures read again from the live records at the
    /// entry, mapping and adjustment numbers it recorded, and whether they
    /// equal its snapshot (`ReturnNotFinalised` otherwise). Needs the
    /// receivables, payables and ledger view capabilities.
    pub async fn reproduce_return(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Reproduction> {
        let (loaded, registration, stored) = {
            let c = db.get().await.map_err(Error::from)?;
            authorize(&**c, s, company, VIEW).await?;
            let loaded = load(&**c, s, company, id).await?;
            if loaded.finalised().is_none() {
                return Err(SstError::ReturnNotFinalised);
            }
            let registration =
                registrations::get(&**c, s.tenant(), company, loaded.tax_return.registration_id)
                    .await?
                    .ok_or(Error::Invalid)?;
            let stored = snapshot(&**c, s.tenant(), company, &loaded, Some(&registration)).await?;
            (loaded, registration, stored)
        };
        let standing = loaded.standing(stored.through_adjustment_number.unwrap_or_default());
        let figures = self
            .compute(
                db,
                s,
                company,
                &loaded.period(),
                &registration,
                &standing,
                Pins {
                    through_entry_number: Some(stored.through_entry_number),
                    through_mapping_number: Some(stored.through_mapping_number),
                },
            )
            .await?;
        Ok(Reproduction {
            reproduced: same_amounts(&figures, &stored),
            figures,
        })
    }

    /// One return's report for an export: authorized, and refused when it
    /// was discarded.
    pub(crate) async fn export_report(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<(String, ReturnReport)> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let name = bilibi_company::identity(&**c, s, company)
            .await?
            .ok_or(SstError::CompanyNotFound)?
            .display_name;
        let loaded = load(&**c, s, company, id).await?;
        if loaded.status() == ReturnStatus::Discarded {
            return Err(SstError::ReturnDiscarded);
        }
        Ok((name, self.report(db, s, company, loaded).await?))
    }
}
