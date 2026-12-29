//! The receiver belongs to this open form. Dropping it cancels the read on
//! replacement, cancel, navigation or Save, including a refused Save.
use super::*;
use crate::agent_operations::suggest::KEY;
use bilibi_database::Db;
use bilibi_ui::page::Change;
use std::collections::HashSet;
use tokio::sync::{broadcast, oneshot};

type Answer = std::result::Result<Value, &'static str>;
const FAILED: &str = "Couldn’t read the invoice. Try again or enter the details yourself.";
const UNCLEAR: &str =
    "Choose one invoice in a PDF with selectable text, or enter the details yourself.";

#[derive(Default)]
pub(super) struct Fill {
    pub(super) owner: Option<(i64, i64, i64)>,
    file: Option<u64>,
    recipient: Option<(String, String)>,
    waiting: Option<oneshot::Receiver<Answer>>,
    message: Option<String>,
    total: Option<String>,
    edited: HashSet<String>,
    // Only fields still owned by the suggestion can be undone.
    pub(super) original: BTreeMap<&'static str, String>,
}

impl Fill {
    fn key(&self) -> Option<String> {
        Some(format!("{}-{}", self.file?, self.recipient.as_ref()?.1))
    }

    pub(super) fn owner(scope: &Scope) -> Option<(i64, i64, i64)> {
        Some((scope.tenant(), scope.user(), company(scope)?))
    }

    pub(super) fn label(&self, key: &str, label: &str) -> String {
        if self.original.contains_key(key) {
            format!("{label} · From file")
        } else {
            label.into()
        }
    }

    pub(super) fn view(&self) -> Result<Option<FillView>> {
        let action = if !self.original.is_empty() {
            Some(render(Button {
                id: "payables-undo-fill",
                button_type: "button",
                event: "undo_fill",
                body: Html::text("Undo fill"),
                ..Button::default()
            })?)
        } else if let (Some((provider, _)), Some(key)) = (&self.recipient, self.key()) {
            let busy = self.waiting.is_some();
            let label = if busy {
                "Reading invoice…".to_string()
            } else {
                format!("Fill from file with {provider}")
            };
            Some(render(Button {
                id: "payables-fill",
                button_type: "button",
                event: "fill_file",
                data_key: &key,
                class: "max-w-full break-all",
                disabled: busy,
                aria_busy: busy,
                body: Html::text(&label),
                ..Button::default()
            })?)
        } else {
            None
        };
        if action.is_none() && self.message.is_none() {
            return Ok(None);
        }
        Ok(Some(FillView {
            action,
            disclosure: self
                .recipient
                .as_ref()
                .filter(|_| self.original.is_empty() && self.waiting.is_none())
                .map(|(name, _)| {
                    format!("Sends text from one invoice of up to 5 pages to {name}.")
                }),
            message: self.message.clone(),
            total: self.total.clone(),
        }))
    }

    pub(super) fn stop(&mut self) {
        self.waiting = None;
    }

    pub(super) fn edited(&self, key: &str) -> bool {
        self.edited.contains(key)
    }

    pub(super) fn track(&mut self, d: &Draft, fields: &mut HashMap<&str, &str>, edit: bool) {
        for (key, old) in [
            ("vendor", &d.vendor),
            ("number", &d.number),
            ("date", &d.date),
            ("due", &d.due),
            ("currency", &d.currency),
            ("exchange_rate", &d.exchange_rate),
        ] {
            let Some(&value) = fields.get(key) else {
                continue;
            };
            if value == old {
                continue;
            }
            // A full-form edit can cross a completed read on the wire.
            // Ignore only unchanged echoes of fields from the older render.
            // Save always reads the exact submitted form.
            if edit && fields.get(format!("{key}_before").as_str()) == Some(&value) {
                fields.remove(key);
                continue;
            }
            self.edited.insert(key.into());
            self.original.remove(key);
            if key == "exchange_rate" {
                self.original.remove("currency");
            }
        }
    }
}

pub(super) struct FillView {
    pub action: Option<Html>,
    pub disclosure: Option<String>,
    pub message: Option<String>,
    pub total: Option<String>,
}

impl BillForm {
    pub(in crate::web) fn belongs_to(&self, scope: &Scope) -> bool {
        self.fill.owner.is_none() || self.fill.owner == Fill::owner(scope)
    }

    fn ready_pdf(&self) -> Option<&bilibi_ui::UploadEntry> {
        let entry = self.uploads.as_ref()?.entries(INVOICE_FILE).next()?;
        (entry.done()
            && (entry.content_type == "application/pdf"
                || entry.name.to_ascii_lowercase().ends_with(".pdf")))
        .then_some(entry)
    }

    pub(in crate::web) async fn refresh_fill(&mut self, db: &mut Db, scope: &Scope) {
        let id = self.ready_pdf().map(|e| e.id);
        if id != self.fill.file {
            self.undo_fill(db, scope).await;
            self.fill.file = id;
        }
        if id.is_none() {
            self.fill.recipient = None;
            return;
        }
        let recipient = self
            .pages
            .contracts
            .read(db, scope, KEY, &json!({}))
            .await
            .ok()
            .and_then(|answer| {
                let v = &answer["result"];
                Some((
                    v["provider"].as_str()?.to_owned(),
                    v["revision"].as_str()?.to_owned(),
                ))
            });
        if self.fill.recipient != recipient {
            self.fill.stop();
            self.fill.recipient = recipient;
        }
        let Some(rx) = self.fill.waiting.as_mut() else {
            return;
        };
        let result = match rx.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(_) => Err(FAILED),
            Ok(v) => v,
        };
        self.fill.stop();
        match result {
            Ok(v) => self.apply_fill(db, scope, &v).await,
            Err(message) => self.fill.message = Some(message.into()),
        }
    }

    pub(in crate::web) fn begin_fill(
        &mut self,
        scope: &Scope,
        key: Option<&str>,
        wake: broadcast::Sender<Change>,
    ) {
        if self.fill.waiting.is_some()
            || !self.fill.original.is_empty()
            || key.is_none()
            || key != self.fill.key().as_deref()
        {
            return;
        }
        let Some(entry) = self.ready_pdf().filter(|e| Some(e.id) == self.fill.file) else {
            return;
        };
        let Some(buffer) = entry.share() else { return };
        let Some((_, revision)) = self.fill.recipient.clone() else {
            return;
        };
        let (mut tx, rx) = oneshot::channel();
        self.fill.message = None;
        self.fill.total = None;
        self.fill.waiting = Some(rx);
        let scope = scope.clone();
        let media = self.pages.media.clone();
        let contracts = self.pages.contracts.clone();
        self.pages.background.spawn(
            "Read the selected invoice while the person edits the bill",
            move |mut db| async move {
                let read = async {
                    let result = media.pdf_text(&mut db, &scope, buffer.bytes()).await;
                    drop(buffer);
                    let text = result.map_err(|e| match e {
                        bilibi_media::Error::TooManyPdfPages => {
                            "Choose a PDF with 5 pages or fewer."
                        }
                        bilibi_media::Error::PdfReaderUnavailable => {
                            "PDF reading is unavailable. Enter the details yourself."
                        }
                        bilibi_media::Error::InvalidUpload => UNCLEAR,
                        _ => FAILED,
                    })?;
                    let mut reply = contracts
                        .read(
                            &mut db,
                            &scope,
                            KEY,
                            &json!({"revision":revision,"text":text}),
                        )
                        .await
                        .map_err(|_| FAILED)?;
                    match reply["result"]["status"].as_str() {
                        Some("suggested") => Ok(reply["result"].take()),
                        Some("timeout") => {
                            Err("Reading took too long. Try again or enter the details yourself.")
                        }
                        Some("unclear") => Err(UNCLEAR),
                        _ => Err(FAILED),
                    }
                };
                let answer = tokio::select! {biased; _=tx.closed()=>return, result=read=>result};
                if tx.send(answer).is_ok() {
                    let _ = wake.send(Change {
                        tenant: scope.tenant(),
                        user: Some(scope.user()),
                    });
                }
            },
        );
    }

    async fn apply_fill(&mut self, db: &mut Db, scope: &Scope, v: &Value) {
        let mut message = vec![];
        let mut changes = BTreeMap::new();
        for (key, old) in [
            ("number", &self.draft.number),
            ("date", &self.draft.date),
            ("due", &self.draft.due),
            ("currency", &self.draft.currency),
        ] {
            if self.fill.edited(key) {
                continue;
            }
            let Some(value) = v[key].as_str() else {
                if key == "date" {
                    message.push("Check the invoice date.");
                }
                continue;
            };
            if key == "currency"
                && (!self.currencies.iter().any(|c| c.code == value)
                    || self.fill.edited("exchange_rate"))
            {
                continue;
            }
            if value != old {
                changes.insert(key, value.to_owned());
                self.fill.original.insert(key, old.clone());
            }
        }
        if !self.fill.edited("vendor") && self.draft.vendor.is_empty() && !self.linked_order() {
            if let Some(name) = v["supplier"].as_str() {
                let normalize = |s: &str| {
                    s.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                };
                let wanted = normalize(name);
                let mut matches = self
                    .suppliers
                    .iter()
                    .filter(|s| normalize(&s.party.name) == wanted);
                match (matches.next(), matches.next()) {
                    (Some(one), None) => {
                        changes.insert("vendor", one.id.to_string());
                        self.fill.original.insert("vendor", String::new());
                    }
                    (Some(_), Some(_)) => {
                        message.push("Several suppliers have this name. Choose the right one.")
                    }
                    _ => message.push("Choose the supplier."),
                }
            }
        }
        if let (Some(code), Some(value)) = (v["currency"].as_str(), v["total"].as_str()) {
            if let Some(c) = self.currencies.iter().find(|c| c.code == code) {
                if let Ok(total) = Money::parse(value, c.minor_units) {
                    self.fill.total = Some(format!(
                        "Printed total: {code} {}",
                        total.display(c.minor_units)
                    ));
                }
            }
        }
        if changes.is_empty() {
            message.push("No fields were changed.");
        } else {
            message.push("Check the fields marked “From file”.");
        }
        self.fill.message = Some(message.join(" "));
        self.apply_fields(db, scope, changes).await;
    }

    fn linked_order(&self) -> bool {
        self.draft.lines.iter().any(|l| l.order_line.is_some())
    }

    pub(in crate::web) async fn undo_fill(&mut self, db: &mut Db, scope: &Scope) {
        self.fill.stop();
        self.fill.total = None;
        self.fill.message = None;
        let mut changes = std::mem::take(&mut self.fill.original);
        if self.linked_order() {
            changes.remove("vendor");
        }
        self.apply_fields(db, scope, changes).await;
    }

    async fn apply_fields(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        changes: BTreeMap<&'static str, String>,
    ) {
        if changes.is_empty() {
            return;
        }
        let moved = changes.contains_key("vendor");
        let mut event = json!({});
        for (key, value) in &changes {
            event[format!("bill[{key}]")] = json!(value);
        }
        let (currency, date) = self.read(&event);
        if changes.contains_key("due") {
            // Restoring a terms-based date also restores its automatic updates.
            self.draft.filled_due = if !self.fill.original.contains_key("due")
                && self.terms_due().as_ref() == Some(&self.draft.due)
            {
                self.draft.due.clone()
            } else {
                String::new()
            };
        }
        if currency || date {
            self.refresh_spot_rate(db, scope, currency).await;
        }
        if moved {
            self.find_orders(db, scope).await;
        }
    }
}
