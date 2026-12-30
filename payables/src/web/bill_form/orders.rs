//! The purchase order side of the bill form: the picker that adds a supplier's
//! order lines, what each still leaves to bill, and what would hold the bill.
//! Lines come from `finance.payables.order_line.list`, and a bill naming one is
//! matched when it posts as an agent's bill is.
use super::*;
use crate::{
    matching,
    order_lines::{BillableLine, Billing},
};
use bilibi_ui::{PickerHit, RecordPicker};

/// How many order lines the picker shows before the person types more.
const HITS: usize = 20;
const LIST: &str = "finance.payables.order_line.list";
const QUERY: &str = "order_search";

/// The order lines the picker offers now.
#[derive(Default)]
pub(super) struct Offers {
    query: String,
    hits: Vec<BillableLine>,
    /// Names the field a choice comes in, so one choice is never read twice.
    turn: u32,
}

impl Offers {
    fn pick(&self) -> String {
        format!("order_pick_{}", self.turn)
    }
}

impl Pages {
    /// The order lines the contract answers; none when the person may not read
    /// them, so a page falls back to a bill without its order.
    pub(in crate::web) async fn order_lines(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        input: &Value,
    ) -> Vec<BillableLine> {
        match self.contracts.read(db, scope, LIST, input).await {
            Ok(answer) => {
                serde_json::from_value(answer["result"]["records"].clone()).unwrap_or_default()
            }
            Err(_) => Vec::new(),
        }
    }
    /// The named order lines, whatever their order's status.
    pub(in crate::web) async fn named_order_lines(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        ids: &[i64],
        except: Option<i64>,
    ) -> HashMap<i64, BillableLine> {
        let Some(company) = company(scope) else {
            return HashMap::new();
        };
        let mut named = HashMap::new();
        for ids in ids.chunks(100) {
            let mut input = json!({"company_id": company, "order_line_ids": ids});
            if let Some(except) = except {
                input["except_document_id"] = json!(except);
            }
            for line in self.order_lines(db, scope, &input).await {
                named.insert(line.order_line_id, line);
            }
        }
        named
    }
}

impl Line {
    fn blank(&self) -> bool {
        self.order_line.is_none()
            && self.external.is_none()
            && self.tags.is_empty()
            && [&self.description, &self.amount, &self.tariff]
                .iter()
                .all(|text| text.trim().is_empty())
    }
    pub(super) fn typed_quantity(&self) -> Option<Decimal> {
        bilibi_locale::ungrouped(&self.quantity)
            .and_then(|q| Decimal::from_str_exact(&q).ok())
            .filter(|q| *q > Decimal::ZERO && q.normalize().scale() <= 4)
    }
    /// What the order asks for the quantity on this line.
    fn ordered_amount(&self, units: MinorUnits) -> Option<Decimal> {
        let order = self.order.as_ref()?;
        let quantity = self.typed_quantity()?;
        Some(matching::amount_at(quantity, order.unit_price, units))
    }
    /// Puts the order's amount in `amount`, and remembers it did.
    pub(super) fn fill_amount(&mut self, units: Option<MinorUnits>) {
        let amount = units.and_then(|units| {
            let amount = self.ordered_amount(units)?;
            Some(Money::new(amount, units).ok()?.shown(units))
        });
        self.amount = amount.unwrap_or_default();
        self.filled_amount = self.amount.clone();
    }
    /// The line under the heading: which order, and what it leaves to bill.
    pub(super) fn order_note(&self) -> Option<String> {
        let id = self.order_line?;
        Some(match &self.order {
            Some(order) => format!("{} · {}", order.reference(), left(order)),
            None => format!("Purchase order line #{id}"),
        })
    }
    /// Said beside the quantity before saving, when the order cannot take it.
    pub(super) fn quantity_note(&self, earlier: &[Line]) -> Option<String> {
        let order = self.order.as_ref()?;
        let closed = match order.billing {
            Billing::Superseded => Some("The order line was amended"),
            Billing::OrderNotOpen => Some("The order is not open to billing"),
            _ => None,
        };
        if let Some(why) = closed {
            return Some(format!("{why}, so this bill will be held."));
        }
        let quantity = self.typed_quantity()?;
        let taken: Decimal = earlier
            .iter()
            .filter(|line| line.order_line == self.order_line)
            .filter_map(Line::typed_quantity)
            .sum();
        let open = (order.quantity_without_hold - taken).max(Decimal::ZERO);
        if quantity > open {
            let why = if order.billed_quantity >= order.ordered_quantity {
                "Already billed in full".to_owned()
            } else if order.received_quantity.is_zero() {
                "Nothing has been received".to_owned()
            } else if order.quantity_without_hold.is_zero() {
                "Everything received is already billed".to_owned()
            } else if open.is_zero() {
                "Earlier lines take all that can be billed".to_owned()
            } else {
                format!("Only {} can be billed now", f::quantity(open))
            };
            return Some(format!("{why}, so this bill will be held."));
        }
        (quantity + order.waiting_quantity > open).then(|| {
            format!(
                "Another bill waiting to post has {} of these.",
                f::quantity(order.waiting_quantity)
            )
        })
    }
    /// Said beside the amount when it is not what the order comes to.
    pub(super) fn amount_note(&self, currency: &str, units: MinorUnits) -> Option<String> {
        let order = self.order.as_ref()?;
        if order.currency_code != currency {
            return Some(format!(
                "{} is in {}, so this bill will be held.",
                order.order(),
                order.currency_code
            ));
        }
        let quantity = self.typed_quantity()?;
        let billed = Money::parse(&self.amount, units).ok()?.amount();
        let ordered = self.ordered_amount(units)?;
        if billed == ordered {
            return None;
        }
        let at = |price| matching::amount_at(quantity, price, units);
        let within =
            billed >= at(order.lowest_unit_price) && billed <= at(order.highest_unit_price);
        Some(format!(
            "The order comes to {}{}.",
            Money::display_decimal(ordered, units),
            if within {
                ""
            } else {
                ", so this bill will be held"
            }
        ))
    }
}

/// "4 pcs", or the bare quantity of a line without a unit.
fn measured(quantity: Decimal, order: &BillableLine) -> String {
    match &order.unit {
        Some(unit) => format!("{} {unit}", f::quantity(quantity)),
        None => f::quantity(quantity),
    }
}
/// What is left to bill, in a few words.
fn left(order: &BillableLine) -> String {
    match order.billing {
        Billing::ToBill => format!("{} to bill", measured(order.quantity_left, order)),
        Billing::NotReceived => {
            format!("{} not received yet", measured(order.quantity_left, order))
        }
        Billing::Billed if order.waiting_quantity > Decimal::ZERO => format!(
            "nothing left to bill, {} on bills waiting to post",
            measured(order.waiting_quantity, order)
        ),
        Billing::Billed if order.billed_quantity.is_zero() => "nothing left to bill".into(),
        Billing::Billed => format!("{} already billed", measured(order.billed_quantity, order)),
        Billing::Superseded => "replaced by an amendment".into(),
        Billing::OrderNotOpen => "order not open to billing".into(),
    }
}
/// The goods, or what tells the line apart before a receipt describes it.
fn goods(order: &BillableLine) -> String {
    order.description.clone().unwrap_or_else(|| {
        format!(
            "{} at {}",
            measured(order.ordered_quantity, order),
            Money::display_decimal(order.unit_price, None)
        )
    })
}

impl BillForm {
    fn vendor_id(&self) -> Option<i64> {
        self.draft.vendor.trim().parse().ok().filter(|id| *id > 0)
    }

    /// Reads what the picker posts beside the draft: the words typed, whether
    /// they changed, and what was chosen.
    pub(super) fn read_order(&mut self, v: &Value) -> (bool, Option<String>) {
        let posted = |key: &str| v[format!("{PREFIX}[{key}]").as_str()].as_str();
        let query = posted(QUERY).unwrap_or("").trim().to_owned();
        let chosen = posted(&self.offers.pick())
            .filter(|chosen| !chosen.is_empty())
            .map(str::to_owned);
        if chosen.is_some() {
            self.offers.turn += 1;
        }
        let changed = query != self.offers.query;
        self.offers.query = query;
        (changed, chosen)
    }

    /// Finds the lines the picker offers for the supplier and the words typed.
    pub(super) async fn find_orders(&mut self, db: &mut bilibi_database::Db, scope: &Scope) {
        self.offers.hits.clear();
        let (Some(company), Some(vendor), false) = (company(scope), self.vendor_id(), self.note)
        else {
            self.offers.query.clear();
            return;
        };
        // The lines already on the bill are left out of the answer below.
        let taken = self.draft.lines.iter().filter(|l| l.order_line.is_some());
        let mut input = json!({"company_id": company, "vendor_id": vendor,
            "page_size": (HITS + taken.count()).min(100),
            "search": self.offers.query.chars().take(255).collect::<String>()});
        if let Some(old) = self.correcting {
            input["except_document_id"] = json!(old);
        }
        let mut hits = self.pages.order_lines(db, scope, &input).await;
        hits.retain(|hit| !self.names(hit.order_line_id));
        hits.truncate(HITS);
        self.offers.hits = hits;
    }

    fn names(&self, order_line: i64) -> bool {
        let mut lines = self.draft.lines.iter();
        lines.any(|l| l.order_line == Some(order_line))
    }

    /// The order facts of the lines a corrected draft names.
    pub(super) async fn load_orders(&mut self, db: &mut bilibi_database::Db, scope: &Scope) {
        let ids: Vec<i64> = self
            .draft
            .lines
            .iter()
            .filter_map(|l| l.order_line)
            .collect();
        if !ids.is_empty() {
            let named = self
                .pages
                .named_order_lines(db, scope, &ids, self.correcting)
                .await;
            let units = self.doc_units();
            for line in &mut self.draft.lines {
                line.order = line.order_line.and_then(|id| named.get(&id).cloned());
                let typed = std::mem::take(&mut line.amount);
                line.fill_amount(units);
                if line.amount != typed {
                    line.filled_amount.clear();
                    line.amount = typed;
                }
            }
        }
        self.find_orders(db, scope).await;
    }

    pub(super) fn account_warning(&self, line: &Line) -> String {
        if !self.note
            && line
                .order
                .as_ref()
                .is_some_and(|o| o.billing == Billing::ToBill)
        {
            self.accounts.expense_warning(&line.account)
        } else {
            String::new()
        }
    }

    /// Adds what was chosen: one order line, or every line of an order that has
    /// received goods to bill (all that is left when nothing is received yet).
    pub(super) async fn pick_order(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        chosen: &str,
    ) {
        let (Some(company), Some(vendor)) = (company(scope), self.vendor_id()) else {
            return;
        };
        let Some((kind, id)) = chosen
            .split_once(':')
            .and_then(|(kind, id)| Some((kind, id.parse::<i64>().ok()?)))
        else {
            return;
        };
        let mut input = json!({"company_id": company, "vendor_id": vendor});
        if let Some(old) = self.correcting {
            input["except_document_id"] = json!(old);
        }
        let mut lines = if kind == "order" {
            input["order_id"] = json!(id);
            self.pages.order_lines(db, scope, &input).await
        } else {
            input["order_line_ids"] = json!([id]);
            self.pages.order_lines(db, scope, &input).await
        };
        lines.retain(|l| !self.names(l.order_line_id));
        if kind == "order" {
            let wanted = if lines.iter().any(|l| l.billing == Billing::ToBill) {
                Billing::ToBill
            } else {
                Billing::NotReceived
            };
            lines.retain(|l| l.billing == wanted);
        }
        let Some(first) = lines.first() else {
            return;
        };
        if first.currency_code != self.doc_currency() {
            if self.draft.lines.iter().any(|l| !l.blank()) {
                self.notice = Some(format!(
                    "{} is in {} and this bill is in {}. Record a separate bill for it.",
                    first.order(),
                    first.currency_code,
                    self.doc_currency()
                ));
                return;
            }
            self.draft.currency = first.currency_code.clone();
            self.refresh_spot_rate(db, scope, true).await;
        }
        // One answer holds at most 100 lines; the order says how many it has.
        let remaining = match (kind, first.billing) {
            ("order", Billing::ToBill) => first.order_lines_to_bill - self.on_bill(first),
            ("order", _) => first.order_lines_not_received - self.on_bill(first),
            _ => 1,
        };
        let before = self.worked(&BTreeMap::new());
        let typed = self.draft.taxes.clone();
        self.draft.lines.retain(|l| !l.blank());
        let units = self.doc_units();
        lines.truncate(MAX_LINES.saturating_sub(self.draft.lines.len()));
        let left_out = remaining - lines.len() as i64;
        for order in lines {
            self.add_line();
            let Some(line) = self.draft.lines.last_mut() else {
                return;
            };
            line.description = order
                .description
                .clone()
                .unwrap_or_else(|| order.reference());
            if order.quantity_left > Decimal::ZERO {
                line.quantity = order.quantity_left.normalize().to_string();
            }
            if order.billing == Billing::ToBill {
                if let Some(account) = self.accounts.receipt_default() {
                    line.account = account.id.to_string();
                    line.filled_account.clone_from(&line.account);
                }
            }
            line.order_line = Some(order.order_line_id);
            line.order = Some(order);
            line.fill_amount(units);
        }
        if left_out > 0 {
            self.notice = Some(format!(
                "A bill takes {MAX_LINES} lines. {left_out} are left for another bill."
            ));
        }
        self.follow_lines(before, &typed);
        self.offers.query.clear();
    }

    /// How many of the order's lines in the same state are on the bill.
    fn on_bill(&self, order: &BillableLine) -> i64 {
        let named = self.draft.lines.iter().filter_map(|l| l.order.as_ref());
        named
            .filter(|o| o.order_id == order.order_id && o.billing == order.billing)
            .count() as i64
    }

    /// Takes a line off the bill; the last one leaves a blank line.
    pub(super) fn remove_line(&mut self, id: u32) {
        let before = self.worked(&BTreeMap::new());
        let typed = self.draft.taxes.clone();
        self.draft.lines.retain(|l| l.id != id);
        if self.draft.lines.is_empty() {
            self.add_line();
        }
        self.follow_lines(before, &typed);
    }

    /// Takes off the lines of the previous supplier's orders.
    pub(super) fn leave_orders(&mut self) {
        let before = self.worked(&BTreeMap::new());
        let typed = self.draft.taxes.clone();
        let named = self.draft.lines.len();
        self.draft.lines.retain(|l| l.order_line.is_none());
        if self.draft.lines.len() < named {
            self.told =
                Some("The purchase order lines were removed because the supplier changed.".into());
        }
        if self.draft.lines.is_empty() {
            self.add_line();
        }
        self.follow_lines(before, &typed);
        self.offers.query.clear();
    }

    /// The picker above the lines; nothing for a supplier without orders.
    pub(super) fn order_picker(&self) -> Option<RecordPicker> {
        if self.offers.hits.is_empty() && self.offers.query.is_empty() {
            return None;
        }
        let mut hits: Vec<PickerHit> = Vec::new();
        let mut hit = |value: String, label: String, detail: String, known: bool| {
            hits.push(PickerHit {
                value,
                label,
                kind_label: if known {
                    detail
                } else {
                    format!("{detail} · supplier not known")
                },
                instant: None,
            });
        };
        // Words that name goods ask for that line, not for the whole order.
        let by_order = self.offers.query.split_whitespace().all(|word| {
            let word = word.to_ascii_lowercase();
            let number = word.trim_start_matches("po").trim_start_matches('#');
            number.chars().all(|c| c.is_ascii_digit())
        });
        let mut whole: Vec<i64> = Vec::new();
        for order in &self.offers.hits {
            let (count, state) = match order.billing {
                Billing::ToBill => (order.order_lines_to_bill, "to bill"),
                Billing::NotReceived if order.order_lines_to_bill == 0 => {
                    (order.order_lines_not_received, "not received yet")
                }
                _ => (0, ""),
            };
            let count = count - self.on_bill(order);
            if by_order && count > 1 && !whole.contains(&order.order_id) {
                whole.push(order.order_id);
                hit(
                    format!("order:{}", order.order_id),
                    format!("All of {}", order.order()),
                    format!("{count} lines {state}"),
                    order.supplier_known,
                );
            }
            hit(
                format!("line:{}", order.order_line_id),
                goods(order),
                format!("{} · {}", order.order(), left(order)),
                order.supplier_known,
            );
        }
        let pick = self.offers.pick();
        Some(
            RecordPicker::new(
                "payables-record-order",
                PREFIX,
                "order",
                "Add from a purchase order",
                &self.offers.query,
                &hits,
                None,
                ("", ""),
                vec![],
            )
            .form_choice(Field::in_form(PREFIX, &pick))
            .detail_below()
            .open_on_focus(),
        )
    }
}
