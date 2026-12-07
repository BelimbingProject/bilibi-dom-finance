//! Resolves registered `EMBEDS` header and footer panels for a Payables payment request.
use super::RecordPanel;
use crate::{Payment, PaymentRequest};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::contributions::Viewer;
use bilibi_tenancy::Scope;
use bilibi_ui::page::PanelSpec;
use std::collections::HashMap;

pub(super) const HEADER_ACTION_SLOT: &str = "record.payables_payment.actions";

#[derive(Clone)]
pub(super) struct PaymentPanel {
    pub(super) slot: &'static str,
    pub(super) spec: PanelSpec,
}

pub(super) async fn resolve_panels(
    db: &Db,
    scope: &Scope,
    available: &[RecordPanel],
    r: &PaymentRequest,
    payment: Option<&Payment>,
) -> Result<Vec<PaymentPanel>> {
    if available.is_empty() {
        return Ok(Vec::new());
    }
    let (held, is_operator, is_owner) = {
        let c = db.get().await?;
        let held = bilibi_authz::effective_capabilities(&**c, scope).await?;
        let is_operator = match bilibi_tenancy::prove_operator(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        let is_owner = match bilibi_tenancy::prove_owner(&**c, scope).await {
            Ok(_) => true,
            Err(Error::Forbidden) => false,
            Err(error) => return Err(error),
        };
        (held, is_operator, is_owner)
    };
    let viewer = Viewer {
        capabilities: &held,
        operator: is_operator,
        owner: is_owner,
    };
    let company_id = scope.current_company().map_or(0, |c| c.get());
    let payment_id = payment
        .map(|p| p.id.to_string())
        .or_else(|| {
            r.decision
                .as_ref()
                .and_then(|d| d.payment_id)
                .map(|id| id.to_string())
        })
        .unwrap_or_default();
    Ok(available
        .iter()
        .filter(|panel| panel.access.admits(&viewer))
        .map(|panel| PaymentPanel {
            slot: panel.slot,
            spec: PanelSpec {
                id: panel.id.clone(),
                embed: panel.embed.into(),
                path: [
                    ("id".into(), r.id.to_string()),
                    ("company_id".into(), company_id.to_string()),
                    ("status".into(), r.status.clone()),
                    ("payment_id".into(), payment_id.clone()),
                    ("panel".into(), panel.id.clone()),
                ]
                .into(),
                query: HashMap::new(),
            },
        })
        .collect())
}
