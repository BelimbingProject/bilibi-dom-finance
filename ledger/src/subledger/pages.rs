//! The pages over the shared steps: the dialog that imports an opening
//! register ([`OpeningDialog`]) and the panel that applies, refunds and
//! reverses an opening credit ([`CreditPanel`]).
//!
//! A module describes its page once ([`OpeningPage`], [`CreditPage`]) and
//! keeps what only it has: the columns of its source rows, how it writes an
//! amount, and fields no other register asks for. The routes, the declared
//! page writes and the list or record page around these stay the module's.
//! Every read and write goes through the module's own operation contracts.
mod controls;
mod credits;
mod grid;
mod opening;
mod review;

pub use credits::{balance_params, balance_query, text, CreditAmounts, CreditPage, CreditPanel};
pub use grid::{arrange, Grid};
pub use opening::{header_line, Entered, OpeningDialog, OpeningPage, OpeningRows};
pub use review::{open_item, ReviewBook};

use crate::web::{dialog_actions, render};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Alert, Html, StatusKind};

async fn allowed(db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
    let c = db.get().await?;
    Ok(bilibi_authz::decide(&**c, scope, capability).await?.allowed)
}

fn alert(id: &str, kind: StatusKind, text: &str) -> Result<Html> {
    render(Alert {
        id,
        kind,
        body: Html::text(text),
        ..Alert::default()
    })
}
