//! Contra settlements list, creation modal, drop-target handling, and preview.
mod form;
use super::{
    event_type, figure, no_company, render, shell, unavailable, view, EntryLink, Failure, Flash,
    Pages, Read, Refusal, Review, CONTRA_TARGET,
};
use crate::{dates, Contra, ContraContext, ContraOpenItem, MinorUnits, Money, POST_ENTRIES};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, BuiltinColumn, Card, Cell, Choice, CreateButton, EmptyState, Filter,
    FilterToolbar, FlexRow, FlexTable, Header, Html, ListColumns, ListSpec, ListState, PageCounts,
    PageVariant, Pagination, TableEmpty, ToolbarControl,
};
use rust_decimal::Decimal;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

pub(super) const INDEX: &str = "/finance/ledger/contras";
const SIZES: [u64; 3] = [25, 50, 100];

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: SIZES.to_vec(),
        default_page_size: 25,
        filters: BTreeMap::from([(
            "status".into(),
            Filter::one_of(&["all", "active", "reversed"], "all"),
        )]),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("contra list spec")
});

#[derive(Default)]
pub(super) struct Draft {
    pub(super) party: String,
    pub(super) receivable_id: String,
    pub(super) payable_id: String,
    pub(super) contra_date: String,
    pub(super) amount: String,
    pub(super) auto_amount: String,
    pub(super) reference: String,
    pub(super) description: String,
    pub(super) context: Option<ContraContext>,
    pub(super) refusal: Refusal,
    pub(super) notice: String,
    pub(super) preview: Option<Review>,
}

pub(super) struct Contras {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    flash: Flash,
    draft: Option<Draft>,
    pub(super) accounts: Vec<view::Account>,
    can_post: bool,
    pub(super) company_name: String,
    dropped: Option<String>,
    party_param: Option<String>,
}

impl Contras {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>) -> Result<Self> {
        let list = ListState::parse(query, SPEC.clone()).map_err(|_| Error::Invalid)?;
        let columns = ListColumns::mount(
            "ledger-contras-table",
            [
                BuiltinColumn::new("contra", "Contra"),
                BuiltinColumn::new("date", "Date"),
                BuiltinColumn::new("party", "Party"),
                BuiltinColumn::new("invoice", "Invoice"),
                BuiltinColumn::new("bill", "Bill"),
                BuiltinColumn::new("amount", "Amount").right(),
                BuiltinColumn::new("status", "Status"),
                BuiltinColumn::new("entry", "Journal"),
            ]
            .to_vec(),
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            pages,
            list,
            columns,
            flash: Flash::default(),
            draft: None,
            accounts: Vec::new(),
            can_post: false,
            company_name: String::new(),
            dropped: query.get(bilibi_records::DROP_PARAM).cloned(),
            party_param: query.get("party").cloned(),
        })
    }

    async fn load_context(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        party: Option<(&str, i64)>,
    ) -> Result<std::result::Result<ContraContext, String>> {
        let mut input = json!({});
        if let Some((kind, id)) = party {
            input["party_kind"] = json!(kind);
            input["party_id"] = json!(id);
        }
        match self
            .pages
            .read(db, scope, "finance.ledger.contra.context", input)
            .await?
        {
            Read::Found(v) => Ok(serde_json::from_value(v)
                .map_err(|_| "Contra context could not be read.".to_owned())),
            Read::Denied => Ok(Err(super::DENIED.to_owned())),
            Read::Refused(msg) => Ok(Err(msg)),
            _ => Ok(Err("Contra context could not be loaded.".to_owned())),
        }
    }

    pub(super) fn parse_party_key(key: &str) -> Option<(&str, i64)> {
        let (kind, raw) = key.split_once(':')?;
        let id = raw.parse::<i64>().ok().filter(|n| *n > 0)?;
        matches!(kind, "company" | "person").then_some((kind, id))
    }

    pub(super) fn item_units(item: &ContraOpenItem) -> Option<MinorUnits> {
        MinorUnits::new(i64::from(item.currency_minor_units))
    }

    fn suggested_amount(inv: Option<&ContraOpenItem>, bill: Option<&ContraOpenItem>) -> String {
        let (Some(i), Some(b)) = (inv, bill) else {
            return String::new();
        };
        if i.currency_code != b.currency_code {
            return String::new();
        }
        let min = i.open_balance.amount().min(b.open_balance.amount());
        if min <= Decimal::ZERO {
            return String::new();
        }
        Money::new(
            min,
            MinorUnits::new(i64::from(i.currency_minor_units))
                .unwrap_or(MinorUnits::new(2).unwrap()),
        )
        .map(|m| {
            m.shown(
                MinorUnits::new(i64::from(i.currency_minor_units))
                    .unwrap_or(MinorUnits::new(2).unwrap()),
            )
        })
        .unwrap_or_else(|_| min.normalize().to_string())
    }

    fn choose_initial_pair(ctx: &ContraContext, draft: &mut Draft) {
        let party = ctx.selected_party.as_ref().or_else(|| ctx.parties.first());
        draft.party = party
            .map(|p| format!("{}:{}", p.party_kind, p.party_id))
            .unwrap_or_default();
        let mut chosen = None;
        for inv in &ctx.open_invoices {
            if let Some(bill) = ctx
                .open_bills
                .iter()
                .find(|b| b.currency_code == inv.currency_code)
            {
                chosen = Some((inv, bill));
                break;
            }
        }
        if let Some((inv, bill)) = chosen {
            draft.receivable_id = inv.id.to_string();
            draft.payable_id = bill.id.to_string();
        } else {
            draft.receivable_id = ctx
                .open_invoices
                .first()
                .map(|i| i.id.to_string())
                .unwrap_or_default();
            draft.payable_id = ctx
                .open_bills
                .first()
                .map(|b| b.id.to_string())
                .unwrap_or_default();
        }
        let inv = ctx
            .open_invoices
            .iter()
            .find(|i| i.id.to_string() == draft.receivable_id);
        let bill = ctx
            .open_bills
            .iter()
            .find(|b| b.id.to_string() == draft.payable_id);
        draft.auto_amount = Self::suggested_amount(inv, bill);
        draft.amount = draft.auto_amount.clone();
    }

    async fn open_dialog(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        requested_party: Option<(&str, i64)>,
        requested_label: Option<&str>,
    ) -> Result<()> {
        if !self.can_post {
            self.flash.error(super::DENIED);
            return Ok(());
        }
        if self.accounts.is_empty() {
            if let Ok(list) = self.pages.chart(db, scope).await? {
                self.accounts = list;
            }
        }
        let mut ctx = match self.load_context(db, scope, requested_party).await? {
            Ok(c) => c,
            Err(msg) => {
                self.flash.error(msg);
                return Ok(());
            }
        };
        if requested_party.is_none() && ctx.selected_party.is_none() {
            if let Some(first) = ctx.parties.first() {
                if let Ok(loaded) = self
                    .load_context(db, scope, Some((&first.party_kind, first.party_id)))
                    .await?
                {
                    ctx = loaded;
                }
            }
        }
        if let Some((kind, id)) = requested_party {
            let matching = ctx.selected_party.as_ref().is_some_and(|p| {
                (p.party_kind.as_str(), p.party_id) == (kind, id)
                    && !ctx.open_invoices.is_empty()
                    && !ctx.open_bills.is_empty()
            });
            if !matching {
                let name = requested_label.unwrap_or("This party");
                self.flash.error(format!(
                    "{name} needs both an open receivable invoice and an open payable bill before posting a contra settlement."
                ));
                return Ok(());
            }
        }
        let today = self.pages.today(db, scope).await?.to_string();
        let mut draft = Draft {
            contra_date: today,
            ..Draft::default()
        };
        Self::choose_initial_pair(&ctx, &mut draft);
        draft.context = Some(ctx);
        self.draft = Some(draft);
        Ok(())
    }

    async fn handle_initial_drop(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(raw) = self.dropped.take() {
            match self
                .pages
                .records
                .receive(db, scope, CONTRA_TARGET, &raw)
                .await?
            {
                Ok(records) => {
                    if let [party] = records.as_slice() {
                        if let Ok(pid) = party.id.parse::<i64>() {
                            self.open_dialog(
                                db,
                                scope,
                                Some((&party.reference.kind, pid)),
                                party.label.as_deref(),
                            )
                            .await?;
                        }
                    }
                }
                Err(refusal) => self.flash.error(refusal.message()),
            }
            return Ok(());
        }
        if let Some(raw) = self.party_param.take() {
            if let Some((kind, id)) = Self::parse_party_key(&raw) {
                self.open_dialog(db, scope, Some((kind, id)), None).await?;
            }
        }
        Ok(())
    }

    fn draft_input(draft: &Draft) -> serde_json::Value {
        let mut input = json!({
            "contra_date": draft.contra_date.trim(),
            "amount": draft.amount.trim(),
        });
        if let Some((kind, id)) = Self::parse_party_key(&draft.party) {
            input["party_kind"] = json!(kind);
            input["party_id"] = json!(id);
        }
        if let Ok(rid) = draft.receivable_id.trim().parse::<i64>() {
            input["receivable_document_id"] = json!(rid);
        }
        if let Ok(pid) = draft.payable_id.trim().parse::<i64>() {
            input["payable_document_id"] = json!(pid);
        }
        let r = draft.reference.trim();
        if !r.is_empty() {
            input["reference"] = json!(r);
        }
        let d = draft.description.trim();
        if !d.is_empty() {
            input["description"] = json!(d);
        }
        input
    }

    async fn list_all(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<std::result::Result<Vec<Contra>, Read>> {
        let mut items = Vec::new();
        let mut after: Option<i64> = None;
        for _ in 0..20 {
            let mut input = json!({"page_size": 100});
            if let Some(status) = self.list.filters.get("status").map(String::as_str) {
                if matches!(status, "active" | "reversed") {
                    input["status"] = json!(status);
                }
            }
            if let Some(id) = after {
                input["after"] = json!(id);
            }
            match self
                .pages
                .read(db, scope, "finance.ledger.contra.list", input)
                .await?
            {
                Read::Found(v) => {
                    let page: Vec<Contra> = view::parse(v["records"].clone()).unwrap_or_default();
                    items.extend(page);
                    after = v["next_after"].as_i64();
                    if after.is_none() {
                        break;
                    }
                }
                other => return Ok(Err(other)),
            }
        }
        Ok(Ok(items))
    }

    fn apply_form(ctx_party_changed: bool, draft: &mut Draft, values: &HashMap<String, String>) {
        let next_party = values.get("party").cloned().unwrap_or_default();
        let next_inv = values
            .get("receivable_document_id")
            .cloned()
            .unwrap_or_default();
        let next_bill = values
            .get("payable_document_id")
            .cloned()
            .unwrap_or_default();
        let next_date = values.get("contra_date").cloned().unwrap_or_default();
        let next_amt = values.get("amount").cloned().unwrap_or_default();
        let next_ref = values.get("reference").cloned().unwrap_or_default();
        let next_desc = values.get("description").cloned().unwrap_or_default();

        let docs_changed = !ctx_party_changed
            && (next_inv != draft.receivable_id || next_bill != draft.payable_id);
        let manual_amount = !next_amt.is_empty() && next_amt != draft.auto_amount;

        draft.party = next_party;
        draft.receivable_id = next_inv;
        draft.payable_id = next_bill;
        if !next_date.is_empty() {
            draft.contra_date = next_date;
        }
        draft.reference = next_ref;
        draft.description = next_desc;
        draft.amount = next_amt;

        if docs_changed && !manual_amount {
            if let Some(ctx) = &draft.context {
                let inv = ctx
                    .open_invoices
                    .iter()
                    .find(|i| i.id.to_string() == draft.receivable_id);
                let bill = ctx
                    .open_bills
                    .iter()
                    .find(|b| b.id.to_string() == draft.payable_id);
                let suggested = Self::suggested_amount(inv, bill);
                draft.auto_amount = suggested.clone();
                draft.amount = suggested;
            }
        }
        draft.preview = None;
        draft.refusal = Refusal::default();
        draft.notice.clear();
    }

    async fn view(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<LiveBody> {
        if Pages::company(scope).is_none() {
            return Ok(LiveBody {
                html: shell(
                    "ledger-contras-page",
                    PageVariant::List,
                    &self.flash,
                    no_company("ledger-contras-no-company")?,
                )?,
                ..LiveBody::default()
            });
        }
        self.can_post = self.pages.allowed(db, scope, POST_ENTRIES).await?;
        self.company_name = self.pages.company_name(db, scope).await?;
        self.handle_initial_drop(db, scope).await?;

        let items = match self.list_all(db, scope).await? {
            Ok(v) => v,
            Err(refused) => {
                let mut page = render(Header {
                    title: Html::text("Contra settlements"),
                    subtitle: &self.company_name,
                    ..Header::default()
                })?;
                page.push(&unavailable(
                    "ledger-contras-refused",
                    "contra settlements",
                    &refused,
                )?);
                return Ok(LiveBody {
                    html: shell("ledger-contras-page", PageVariant::List, &self.flash, page)?,
                    ..LiveBody::default()
                });
            }
        };

        let search = self.list.search.trim().to_lowercase();
        let filtered: Vec<&Contra> = items
            .iter()
            .filter(|c| {
                if search.is_empty() {
                    return true;
                }
                c.contra_reference.to_lowercase().contains(&search)
                    || c.party_name.to_lowercase().contains(&search)
                    || c.party_code.to_lowercase().contains(&search)
                    || c.receivable_document_reference
                        .to_lowercase()
                        .contains(&search)
                    || c.payable_document_reference
                        .to_lowercase()
                        .contains(&search)
                    || c.reference
                        .as_deref()
                        .is_some_and(|r| r.to_lowercase().contains(&search))
            })
            .collect();

        let total = filtered.len() as u64;
        let start = ((self.list.page.saturating_sub(1)) * self.list.page_size) as usize;
        let page_items: Vec<&Contra> = filtered
            .into_iter()
            .skip(start)
            .take(self.list.page_size as usize)
            .collect();

        self.columns.load(&page_items, |c| c.id.to_string());
        let mut rows = Vec::with_capacity(page_items.len());
        for c in &page_items {
            let u = MinorUnits::new(i64::from(c.currency_minor_units));
            let status = if c.reversal.is_some() {
                Badge::status(BadgeKind::Warning, "Reversed")
            } else {
                Badge::status(BadgeKind::Success, "Posted")
            };
            let amount_label = if c.currency_code != c.functional_currency_code {
                format!("{} {}", c.amount.display(u), c.currency_code)
            } else {
                c.amount.display(u)
            };
            let mut row = FlexRow::new(c.id.to_string())
                .slot(
                    "contra",
                    render(ContraLink {
                        href: &format!("{INDEX}/{}", c.id),
                        label: &c.contra_reference,
                    })?,
                )
                .cell("date", Cell::text(dates::display_text(&c.contra_date)))
                .cell(
                    "party",
                    Cell::text(format!("{} ({})", c.party_name, c.party_code)),
                )
                .slot(
                    "invoice",
                    render(ContraLink {
                        href: &format!(
                            "/finance/receivables/invoices/{}",
                            c.receivable_document_id
                        ),
                        label: &c.receivable_document_reference,
                    })?,
                )
                .slot(
                    "bill",
                    render(ContraLink {
                        href: &format!("/finance/payables/bills/{}", c.payable_document_id),
                        label: &c.payable_document_reference,
                    })?,
                )
                .slot("amount", figure(&amount_label)?)
                .slot("status", render(status)?)
                .slot(
                    "entry",
                    render(EntryLink {
                        id: c.ledger_entry_id,
                        label: &format!("#{}", c.ledger_entry_number),
                    })?,
                );
            row.dom_id = Some(format!("ledger-contra-{}", c.id));
            rows.push(row);
        }

        let actions = if self.can_post {
            render(CreateButton {
                noun: "Contra settlement",
                id: "ledger-contras-new",
                event: "new_contra",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };

        let mut body = render(Header {
            title: Html::text("Contra settlements"),
            subtitle: &self.company_name,
            title_actions: Html::EMPTY,
            actions,
        })?;

        let status = self
            .list
            .filters
            .get("status")
            .map(String::as_str)
            .unwrap_or("all");
        let toolbar = FilterToolbar::new(
            "ledger-contras-filters",
            vec![
                ToolbarControl::search(
                    "ledger-contras-search",
                    "search",
                    "Search contras",
                    &self.list.search,
                    "Search reference, party, invoice or bill",
                ),
                ToolbarControl::select(
                    "ledger-contras-status",
                    &format!("{FILTERS_FORM}[status]"),
                    "Status",
                    status,
                    vec![
                        Choice::new("All statuses", "all"),
                        Choice::new("Posted", "active"),
                        Choice::new("Reversed", "reversed"),
                    ],
                ),
            ],
        );
        body.push(&render(toolbar)?);

        let mut table = FlexTable::new("ledger-contras-table", self.columns.flex_columns(), rows)
            .phone_columns(&["contra", "party", "amount", "status"]);
        table.caption = "Contra settlements";
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.add_query = &self.columns.add_query;
        table.empty = Some(TableEmpty::Content(render(EmptyState::missing(
            "No contra settlements yet",
            "Offset an open customer invoice against an open supplier bill for a party traded on both sides.",
        ))?));

        let mut card = render(table)?;
        card.push(&render(Pagination::new(
            "ledger-contras-pagination",
            PageCounts::new(self.list.page, self.list.page_size, total),
            &SIZES,
        ))?);
        body.push(&render(Card {
            id: "ledger-contras-card",
            inner_class: "p-0",
            body: card,
            ..Card::default()
        })?);

        if let Some(draft) = &self.draft {
            body.push(&self.render_modal(draft)?);
        }

        let html = shell("ledger-contras-page", PageVariant::List, &self.flash, body)?;
        let html = match self
            .pages
            .records
            .drop_target(CONTRA_TARGET)
            .filter(|_| self.can_post)
        {
            Some(target) => target
                .zone()
                .wrap("ledger-contras-drop", Html::raw(html))
                .to_string(),
            None => html,
        };
        Ok(LiveBody {
            html,
            rows: page_items.len(),
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for Contras {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Params(query) => {
                    self.list =
                        ListState::parse(query, SPEC.clone()).map_err(|_| Error::Invalid)?;
                    self.dropped = query.get(bilibi_records::DROP_PARAM).cloned();
                    self.party_param = query.get("party").cloned();
                }
                LiveInput::Refresh => {}
                LiveInput::Event(payload) => {
                    let event = event_type(payload)?;
                    match event {
                        "clear-flash" => self.flash.dismiss(payload),
                        "new_contra" => {
                            self.flash = Flash::default();
                            self.open_dialog(r.db, r.scope, None, None).await?;
                        }
                        "close_contra" => self.draft = None,
                        "drop_records" => {
                            let text = payload["records"].as_str().unwrap_or("");
                            self.dropped = Some(text.to_owned());
                        }
                        "change_contra" => {
                            let values =
                                params::form_values_checked(payload, "contra", params::FIELD_LIMIT)
                                    .map_err(Error::refused)?;
                            let party_to_load = if let Some(draft) = &mut self.draft {
                                let next_party = values.get("party").cloned().unwrap_or_default();
                                let party_changed = next_party != draft.party;
                                Self::apply_form(party_changed, draft, &values);
                                if party_changed {
                                    Self::parse_party_key(&next_party)
                                        .map(|(k, id)| (k.to_owned(), id))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some((kind, id)) = party_to_load {
                                let res =
                                    self.load_context(r.db, r.scope, Some((&kind, id))).await?;
                                if let Some(draft) = &mut self.draft {
                                    match res {
                                        Ok(ctx) => {
                                            Self::choose_initial_pair(&ctx, draft);
                                            draft.context = Some(ctx);
                                        }
                                        Err(msg) => draft.notice = msg,
                                    }
                                }
                            }
                        }
                        "preview_contra" => {
                            let values =
                                params::form_values_checked(payload, "contra", params::FIELD_LIMIT)
                                    .map_err(Error::refused)?;
                            if let Some(draft) = &mut self.draft {
                                if !values.is_empty() {
                                    Self::apply_form(false, draft, &values);
                                }
                                let input = Self::draft_input(draft);
                                match self
                                    .pages
                                    .review(
                                        r.db,
                                        r.scope,
                                        r.credential,
                                        "preview_contra",
                                        "finance.ledger.contra.post",
                                        input,
                                    )
                                    .await?
                                {
                                    Ok(review) => {
                                        draft.preview = Some(review);
                                        draft.refusal = Refusal::default();
                                        draft.notice.clear();
                                    }
                                    Err(Failure::Refused(refusal)) => {
                                        draft.preview = None;
                                        draft.refusal = refusal;
                                    }
                                    Err(other) => {
                                        draft.preview = None;
                                        draft.notice = other.text("Contra settlement");
                                    }
                                }
                            }
                        }
                        "post_contra" => {
                            let values =
                                params::form_values_checked(payload, "contra", params::FIELD_LIMIT)
                                    .map_err(Error::refused)?;
                            if let Some(draft) = &mut self.draft {
                                if !values.is_empty() {
                                    Self::apply_form(false, draft, &values);
                                }
                                let input = Self::draft_input(draft);
                                match self
                                    .pages
                                    .submit(
                                        r.db,
                                        r.scope,
                                        r.credential,
                                        "post_contra",
                                        "finance.ledger.contra.post",
                                        input,
                                    )
                                    .await?
                                {
                                    Ok(val) => {
                                        let id =
                                            val["result"]["record"]["id"].as_i64().unwrap_or(0);
                                        let reference = val["result"]["record"]["contra_reference"]
                                            .as_str()
                                            .unwrap_or("contra")
                                            .to_owned();
                                        self.draft = None;
                                        self.flash.success(format!(
                                            "Posted contra settlement {reference}."
                                        ));
                                        let mut body = self.view(r.db, r.scope).await?;
                                        if id > 0 {
                                            body.redirect = Some(format!("{INDEX}/{id}"));
                                        }
                                        return Ok(body);
                                    }
                                    Err(Failure::Refused(refusal)) => {
                                        draft.refusal = refusal;
                                    }
                                    Err(other) => {
                                        draft.notice = other.text("Contra settlement");
                                    }
                                }
                            }
                        }
                        "filters" => {
                            let posted = params::form_values_checked(
                                payload,
                                FILTERS_FORM,
                                params::FIELD_LIMIT,
                            )
                            .map_err(Error::refused)?;
                            self.list.apply_filters(&posted);
                        }
                        "page" => self.list.put_page(payload["page"].as_str()),
                        "page_size" => {
                            if let Some(sz) = payload["page_size"].as_str() {
                                let mut m = HashMap::new();
                                m.insert("perPage".into(), sz.to_owned());
                                self.list.apply_filters(&m);
                            }
                        }
                        "ledger-contras-table" => {
                            let _ = self.columns.handle(
                                &params::string_values_checked(payload, params::FIELD_LIMIT)
                                    .map_err(Error::refused)?,
                            );
                        }
                        _ => {}
                    }
                }
            }
            self.view(r.db, r.scope).await
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<a href="{{ href }}" class="text-link hover:underline">{{ label }}</a>"#,
    ext = "html"
)]
struct ContraLink<'a> {
    href: &'a str,
    label: &'a str,
}
