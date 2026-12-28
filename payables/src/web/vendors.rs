//! Vendor settings, through the same contracts as agents. Company creation and
//! relationships belong to Core. The page's state and its reads are here; the
//! list is drawn in `vendors/list.rs`, the Add supplier dialog (and the "Add
//! to…" drop that opens it) in `vendors/form.rs`, and every live event in
//! `vendors/events.rs`.
mod events;
mod form;
mod list;

use super::{company, render, Pages, PAGES};
use crate::{vendors::Supplier, Vendor, MANAGE_SETTINGS};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    ListPage, MinorUnits, Money, MultiPartyChooser, PartyErrors, PartyPickerContext,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    *,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

const FORM: &str = "vendor";
const SIZES: [u64; 3] = [25, 50, 100];
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: SIZES.to_vec(),
        ..ListSpec::default()
    }
    .shared()
    .expect("vendor list")
});
struct Create {
    chooser: MultiPartyChooser,
    values: HashMap<String, String>,
    errors: PartyErrors,
}
pub(super) struct Vendors {
    pages: Pages,
    /// Records an "Add to…" link carried (`?drop=`), opened once on first use.
    dropped: Option<String>,
    /// The company the page has read; `None` before the first read.
    read_for: Option<i64>,
    /// The page of suppliers on screen, and how many the search finds.
    rows: Vec<Supplier>,
    total: u64,
    /// The company's day, which addresses and overdue amounts are read for.
    today: String,
    /// The postable accounts, the tax codes and the goods received not
    /// invoiced accounts the editors in each row offer from.
    accounts: Vec<Value>,
    taxes: Vec<Value>,
    received: Vec<i64>,
    /// What is owed to each supplier today and how much of it is overdue,
    /// from the aging report; `None` when the person may not read it.
    owing: Option<HashMap<i64, (Money, Money)>>,
    units: Option<MinorUnits>,
    list: ListState,
    columns: ListColumns,
    can_manage: bool,
    /// Whether a new supplier relationship may be recorded in Companies.
    may_record: bool,
    create: Option<Create>,
    notice: Option<(StatusKind, String)>,
    company_name: String,
    states: CommitStates,
    actions: std::collections::BTreeMap<&'static str, Vec<bilibi_records::AddTo>>,
}
impl Vendors {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            pages,
            dropped: query.get(bilibi_records::DROP_PARAM).cloned(),
            read_for: None,
            rows: vec![],
            total: 0,
            today: String::new(),
            accounts: vec![],
            taxes: vec![],
            received: vec![],
            owing: None,
            units: None,
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Invalid)?,
            columns: ListColumns::mount(
                "payables-vendors-table",
                [
                    ("code", "Code"),
                    ("company", "Supplier"),
                    ("owed", "Owed"),
                    ("overdue", "Overdue"),
                    ("terms", "Terms (days)"),
                    ("payable", "Payable account"),
                    ("expense", "Default expense"),
                    ("tax", "Default tax"),
                    ("bank_account", "Bank account"),
                    ("bank_code", "Bank code"),
                    ("payee_id", "Payee ID"),
                    ("national_id", "National ID"),
                    ("active", "Status"),
                    ("relationship", "Company record"),
                ]
                .into_iter()
                .map(|(k, l)| {
                    let column = BuiltinColumn::new(k, l);
                    if matches!(k, "owed" | "overdue") {
                        column.right()
                    } else {
                        column
                    }
                })
                .collect(),
            )
            .map_err(|_| Error::Internal)?,
            can_manage: false,
            may_record: false,
            create: None,
            notice: None,
            company_name: String::new(),
            states: CommitStates::default(),
            actions: std::collections::BTreeMap::new(),
        })
    }
    fn context(&self) -> PartyPickerContext {
        PartyPickerContext {
            records: self.pages.records.clone(),
            contracts: self.pages.contracts.clone(),
            service: PAGES,
            role: "vendor",
        }
    }
    /// Reads everything the page shows. Only the first draw, the refresh and a
    /// change of company need it; an event reads the page of suppliers it
    /// changed (`show`) or nothing.
    pub(super) async fn reload(&mut self, db: &mut bilibi_database::Db, s: &Scope) -> Result<()> {
        self.can_manage = self.pages.allowed(db, s, MANAGE_SETTINGS).await?;
        self.may_record = self.context().may_record(db, s).await?;
        self.read_for = company(s);
        let Some(company) = self.read_for else {
            self.rows.clear();
            self.total = 0;
            return Ok(());
        };
        self.company_name = self.pages.company_name(db, s).await;
        self.actions.clear();
        for kind in ["company", "person"] {
            let mut offered = self.pages.records.add_to(db, s, kind).await?;
            offered.retain(|target| target.id != crate::web::VENDOR_TARGET);
            self.actions.insert(kind, offered);
        }
        self.today = self.pages.today(db, s).await?.to_string();
        // The aging report's first bucket is not yet due; the rest are overdue.
        self.owing = self
            .read(
                db,
                s,
                "finance.payables.aging.get",
                json!({"company_id":company,"as_of":self.today}),
            )
            .await
            .ok()
            .and_then(|aged| serde_json::from_value::<crate::AgedPayables>(aged).ok())
            .map(|aged| {
                aged.parties
                    .iter()
                    .filter_map(|p| {
                        let owed: Money = p.buckets.iter().copied().sum();
                        let overdue: Money = p.buckets.iter().skip(1).copied().sum();
                        Some((p.vendor_id?, (owed, overdue)))
                    })
                    .collect()
            });
        self.units = self.pages.units(db, s).await;
        (self.accounts, self.taxes, self.received) = self.choices(db, s, company).await?;
        self.show(db, s).await
    }
    /// Reads the page of suppliers the search and the pager ask for.
    async fn show(&mut self, db: &mut bilibi_database::Db, s: &Scope) -> Result<()> {
        let Some(company) = company(s) else {
            return Ok(());
        };
        let found: ListPage<Supplier> = serde_json::from_value(
            self.read(
                db,
                s,
                "finance.payables.vendor.page",
                json!({
                    "company_id": company,
                    "search": self.list.search,
                    "page": self.list.page,
                    "page_size": self.list.page_size,
                    "as_of": self.today,
                }),
            )
            .await?,
        )
        .map_err(|_| Error::Internal)?;
        self.list.page = found.page.unsigned_abs();
        self.total = found.total.unsigned_abs();
        self.rows = found.records;
        Ok(())
    }
    /// An Owed or Overdue cell: the amount, or "—" when nothing is owed or
    /// the person may not read aging.
    fn owing_cell(&self, vendor: i64, overdue: bool) -> Cell {
        let amount = self
            .owing
            .as_ref()
            .and_then(|owing| owing.get(&vendor))
            .map(|(owed, late)| if overdue { *late } else { *owed })
            .filter(|amount| !amount.is_zero());
        Cell::text(amount.map_or_else(|| "—".into(), |amount| amount.display(self.units)))
    }
    async fn read(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        key: &str,
        input: Value,
    ) -> Result<Value> {
        self.pages
            .contracts
            .read(db, s, key, &input)
            .await
            .map(|mut v| v["result"].take())
            .map_err(|e| match e {
                bilibi_agent_api::Error::Forbidden => Error::Forbidden,
                bilibi_agent_api::Error::Backend(e) => e,
                _ => Error::Internal,
            })
    }
    fn button(id: &str, event: &str, label: &str, name: &str, value: &str) -> Result<Html> {
        render(Button {
            id,
            button_type: "button",
            event,
            name,
            value,
            body: Html::text(label),
            ..Button::default()
        })
    }
    fn inline(&self, v: &Vendor, key: &str, label: &str, value: String) -> InlineField {
        let mut field = InlineField::new(format!("vendor-{}-{key}", v.id), key, label, value)
            .status(self.states.get(&format!("{}-{key}", v.id)));
        field.id_value = v.id.to_string();
        field.save_event = "save_vendor".into();
        field.allow_empty = true;
        if !self.can_manage {
            field = field.readonly();
        }
        field
    }
}
impl LiveState<Scope, Error> for Vendors {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        // Hand the event future straight to the host so a write does not
        // also carry a page refresh on the worker stack.
        match r.input {
            LiveInput::Event(v) => Box::pin(self.event(r.db, r.scope, r.credential, v)),
            LiveInput::Refresh | LiveInput::Params(_) => Box::pin(async move {
                self.reload(r.db, r.scope).await?;
                Ok(LiveBody {
                    html: self.body()?,
                    ..LiveBody::default()
                })
            }),
        }
    }
}
