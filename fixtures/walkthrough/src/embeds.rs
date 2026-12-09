//! Test-only `EMBEDS` contributions for a record page's panel slots, so a
//! walkthrough proves a header slot and a slot below the record actually
//! mount: one panel is gated by a Payables write capability the viewer does
//! not hold, the other only needs a signed-in person. A record page keeps
//! them in its `Pages` and resolves them with
//! `bilibi_finance_ledger::resolve_panels`.
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Contribution, Embed, EmbedContext, EMBEDS},
    Layer, Module, Provenance, Service,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveRequest, LiveState, MountFuture, Page, PageFuture, PageRequest,
        PageService,
    },
    Html,
};
use std::sync::Arc;

/// The fixture module that serves the proof panels.
pub const MODULE: &str = "extensions/finance_walkthrough_panels";
/// Its page service.
pub const SERVICE: &str = "extensions/finance_walkthrough_panels.pages";
/// The header slot of the Payables payment page.
pub const HEADER_SLOT: &str = "record.payables_payment.actions";
/// A slot below the Payables payment page's sections.
pub const FOOTER_SLOT: &str = "record.payables_payment.details";
/// The header embed and its id.
pub const HEADER_EMBED: &str = "walkthrough.finance.payment-header";
/// The footer embed and its id.
pub const FOOTER_EMBED: &str = "walkthrough.finance.payment-footer";
/// The capability the header embed needs; the manager holds it, the viewer not.
pub const HEADER_CAPABILITY: &str = "finance.payables.payments.post";

struct Panels;

struct Panel {
    id: String,
    fields: Vec<(String, String)>,
}

impl LiveState<Scope, Error> for Panel {
    fn update<'a>(&'a mut self, _request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut text = String::new();
            for (key, value) in &self.fields {
                text.push_str(&format!(" {key}={value}"));
            }
            let body = Html::text(text.trim());
            let html = format!(
                "<div id=\"{}\" data-walkthrough-panel>Fixture panel {}</div>",
                Html::text(&self.id),
                body
            );
            Ok(LiveBody {
                html,
                ..LiveBody::default()
            })
        })
    }
}

impl Page<Scope, Error> for Panels {
    fn render<'a>(&'a self, _request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async { Err(Error::NotFound) })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            if request.operation != "panel" {
                return Err(Error::NotFound);
            }
            let id = request
                .path
                .get("panel")
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .cloned()
                .ok_or(Error::Invalid)?;
            let mut fields: Vec<(String, String)> = request
                .path
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            fields.sort();
            let state: Box<dyn LiveState<Scope, Error>> = Box::new(Panel { id, fields });
            Ok(Some(state))
        })
    }
}

inventory::submit! {
    Module { id: MODULE, layer: Layer::Extensions,
        dependencies: &["base/ui"], migrations: &[], services: &[
            Service { id: SERVICE, factory: |_| Ok(Arc::new(PageService::<Scope, Error>(Arc::new(Panels)))) },
        ],
    }
}

inventory::submit! { Contribution::new(EMBEDS, HEADER_EMBED, Provenance { module: MODULE, source: file!(), line: line!() }, &Embed {
    slot: HEADER_SLOT,
    context: EmbedContext::Record { kind: "finance/payables.payment" },
    service: SERVICE,
    operation: "panel",
    access: Access::Capability(HEADER_CAPABILITY),
}) }
inventory::submit! { Contribution::new(EMBEDS, FOOTER_EMBED, Provenance { module: MODULE, source: file!(), line: line!() }, &Embed {
    slot: FOOTER_SLOT,
    context: EmbedContext::Record { kind: "finance/payables.payment" },
    service: SERVICE,
    operation: "panel",
    access: Access::SignedIn,
}) }

/// Reads a mounted payment page once, as a signed-in person, and answers its
/// body HTML with its panels.
pub async fn mounted_panels(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    id: i64,
) -> Result<(String, Vec<bilibi_ui::page::PanelSpec>)> {
    let path = std::collections::HashMap::from([("id".to_string(), id.to_string())]);
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "payment",
            scope: Some(scope),
            path: &path,
            query: &std::collections::HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let body = state
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input: bilibi_ui::page::LiveInput::Refresh,
        })
        .await?;
    Ok((body.html, state.panels()))
}

/// Resolves the registered payment-page panels for `scope` directly, as the
/// page does, without rendering it.
pub async fn resolved_panels(
    db: &Db,
    scope: &Scope,
    fields: &[(&str, String)],
) -> Result<Vec<bilibi_finance_ledger::MountedPanel>> {
    let available = bilibi_finance_ledger::record_panels(
        "finance/payables.payment",
        "payables-payment",
    )
    .map_err(|_| Error::Internal)?;
    bilibi_finance_ledger::resolve_panels(db, scope, &available, fields).await
}

/// Mounts one panel spec through the proof service and answers its first render.
pub async fn mount_panel(
    db: &mut Db,
    services: &bilibi_module_registry::Services,
    scope: &Scope,
    spec: &bilibi_ui::page::PanelSpec,
) -> Result<String> {
    let pages = services.get::<PageService<Scope, Error>>(SERVICE)?;
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "panel",
            scope: Some(scope),
            path: &spec.path,
            query: &spec.query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input: bilibi_ui::page::LiveInput::Refresh,
        })
        .await?
        .html)
}
