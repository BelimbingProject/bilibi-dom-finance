//! The Suppliers list (one row per supplier, its terms, accounts, tax, bank
//! and national ID details, and status editable in place), with the page's
//! header, search, pagination and company drop zone.
use super::Vendors;
use crate::party_sync::LinkedParty;
use crate::web::{company, render};
use crate::Vendor;

enum Shown<'a> {
    Vendor(&'a Vendor),
    Shared(&'a LinkedParty),
}
impl Shown<'_> {
    fn code(&self) -> &str {
        match self {
            Self::Vendor(vendor) => &vendor.code,
            Self::Shared(party) => &party.code,
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Vendor(vendor) => &vendor.party.name,
            Self::Shared(party) => &party.name,
        }
    }
}
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::*;
use serde_json::{json, Value};

impl Vendors {
    pub(in crate::web) async fn body(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
    ) -> Result<String> {
        let mut actions = Html::EMPTY;
        if self.can_manage {
            actions = render(CreateButton {
                noun: "Supplier",
                id: "vendor-add",
                event: "show_vendor",
                ..CreateButton::default()
            })?;
        }
        let mut body = render(Header {
            title: Html::text("Suppliers"),
            subtitle: "",
            title_actions: bilibi_ui::Html::EMPTY,
            actions,
        })?;
        if let Some((kind, message)) = &self.notice {
            body.push(&render(Alert {
                id: "vendors-notice",
                kind: *kind,
                body: Html::text(message),
                ..Alert::default()
            })?);
        }
        let (accounts, taxes) = self.choices(db, s).await?;
        let mut rows = vec![];
        body.push(&render(FilterToolbar::new(
            "vendor-filters",
            vec![ToolbarControl::search(
                "vendor-search",
                "search",
                "Search suppliers",
                &self.list.search,
                "Search suppliers",
            )],
        ))?);
        let search = self.list.search.to_lowercase();
        let mut shown: Vec<Shown<'_>> = self
            .all
            .iter()
            .filter(|v| {
                v.code.to_lowercase().contains(&search)
                    || v.party.name.to_lowercase().contains(&search)
            })
            .map(Shown::Vendor)
            .collect();
        shown.extend(
            self.shared
                .iter()
                .filter(|party| {
                    search.is_empty()
                        || party.code.to_lowercase().contains(&search)
                        || party.name.to_lowercase().contains(&search)
                })
                .map(Shown::Shared),
        );
        shown.sort_by(|left, right| {
            left.code()
                .cmp(right.code())
                .then(left.name().cmp(right.name()))
        });
        let total = shown.len() as u64;
        let start = ((self.list.page.saturating_sub(1)) * self.list.page_size) as usize;
        for item in shown
            .into_iter()
            .skip(start)
            .take(self.list.page_size as usize)
        {
            rows.push(match item {
                Shown::Vendor(v) => self.row(db, s, v, &accounts, &taxes).await?,
                Shown::Shared(party) => self.shared_row(party)?,
            });
        }
        let mut table = FlexTable::new("payables-vendors-table", self.columns.flex_columns(), rows)
            .phone_columns(&["company", "owed", "overdue"])
            .pagination(Pagination::new(
                "vendor-pagination",
                PageCounts::new(self.list.page, self.list.page_size, total),
                &[25, 50, 100],
            ));
        table.actions = self.actions.values().any(|offered| !offered.is_empty());
        table.caption = "Suppliers";
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(render(EmptyState::missing(
            "No suppliers yet",
            "Add a supplier before recording a bill.",
        ))?));
        body.push(&render(table)?);
        if let Some(create) = &self.create {
            body.push(&self.create_dialog(create)?);
        }
        let html = render(bilibi_ui::Page {
            id: "payables-vendors",
            variant: PageVariant::List,
            class: "",
            body,
        })?;
        // Companies and contacts dropped on the page open the same dialog as
        // "Add vendor", so the tile accepts them only while the button shows.
        let zone = self
            .pages
            .records
            .drop_target(crate::web::VENDOR_TARGET)
            .filter(|_| self.can_manage);
        Ok(match zone {
            Some(target) => target
                .zone()
                .wrap("payables-vendors-drop", html)
                .as_str()
                .to_owned(),
            None => html.as_str().to_owned(),
        })
    }

    /// The company's postable accounts and its tax codes, for the editors in each row.
    async fn choices(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
    ) -> Result<(Vec<Value>, Vec<Value>)> {
        Ok(if let Some(company) = company(s) {
            let mut input = json!({"company_id":company,"page_size":100});
            let received = self
                .pages
                .ledger
                .goods_received_accounts(db, s, company)
                .await
                .unwrap_or_default();
            let bill_line: Vec<i64> = self
                .pages
                .ledger
                .list_accounts(db, s, company)
                .await
                .unwrap_or_default()
                .iter()
                .filter(|a| crate::settings::bill_line_account(a, &received))
                .map(|a| a.id)
                .collect();
            let mut accounts = Vec::new();
            loop {
                let a = self
                    .read(db, s, "finance.ledger.account.list", input.clone())
                    .await;
                let a = match a {
                    Ok(a) => a,
                    Err(Error::Forbidden | Error::Unauthorized) => break,
                    Err(e) => return Err(e),
                };
                for row in a["records"].as_array().into_iter().flatten() {
                    if row["active"] == true && row["is_group"] != true {
                        let mut row = row.clone();
                        row["bill_line"] =
                            json!(row["id"].as_i64().is_some_and(|id| bill_line.contains(&id)));
                        accounts.push(row);
                    }
                }
                if a["next_after_code"].is_null() {
                    break;
                }
                input["after_code"] = a["next_after_code"].clone();
            }
            let mut tax_input = json!({"company_id":company,"page_size":100});
            let mut taxes = Vec::new();
            loop {
                let page = self
                    .read(db, s, "finance.payables.tax_code.list", tax_input.clone())
                    .await?;
                taxes.extend(page["records"].as_array().into_iter().flatten().cloned());
                if page["next_after_id"].is_null() {
                    break;
                }
                tax_input["after_id"] = page["next_after_id"].clone();
            }
            (accounts, taxes)
        } else {
            (vec![], vec![])
        })
    }

    /// A vendor relationship that is not a payables row yet. The name opens the Core record.
    fn shared_row(&self, party: &LinkedParty) -> Result<FlexRow> {
        let href = if party.kind == "person" {
            format!("/contacts/{}", party.id)
        } else {
            format!("/companies/{}", party.id)
        };
        let name = render(ActionLink {
            href: &href,
            body: Html::text(&party.name),
            ..ActionLink::default()
        })?;
        let dash = Cell::text("—");
        let mut row = FlexRow::new(format!("shared-{}-{}", party.kind, party.id))
            .cell("code", Cell::text(&party.code))
            .slot("company", name)
            .cell("owed", dash.clone())
            .cell("overdue", dash.clone())
            .cell("terms", dash.clone())
            .cell("payable", dash.clone())
            .cell("expense", dash.clone())
            .cell("tax", dash.clone())
            .cell("bank_account", dash.clone())
            .cell("bank_code", dash.clone())
            .cell("payee_id", dash.clone())
            .cell("national_id", dash.clone())
            .cell("active", dash.clone())
            .cell("relationship", dash);
        self.attach_actions(
            &party.kind,
            &party.id.to_string(),
            &party.name,
            &format!("payables-shared-{}-{}", party.kind, party.id),
            &mut row,
        )?;
        Ok(row)
    }

    fn attach_actions(
        &self,
        kind: &str,
        id: &str,
        name: &str,
        menu_id: &str,
        row: &mut FlexRow,
    ) -> Result<()> {
        let Some(offered) = self.actions.get(kind).filter(|offered| !offered.is_empty()) else {
            return Ok(());
        };
        let party = bilibi_records::Reference::new(kind, id.to_owned());
        row.record = Some((party.kind.clone(), party.id.clone()));
        row.actions = render(AddToMenu::new(
            format!("{menu_id}-actions"),
            name.to_owned(),
            offered
                .iter()
                .map(|target| AddToItem {
                    label: target.label.into(),
                    href: target.href(std::slice::from_ref(&party)),
                    disabled: None,
                })
                .collect(),
        ))?;
        Ok(())
    }

    /// One supplier's row: its company link and facts, and the editors for its terms, accounts, tax and status.
    async fn row(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        v: &Vendor,
        accounts: &[Value],
        taxes: &[Value],
    ) -> Result<FlexRow> {
        let mut row = FlexRow::new(v.id.to_string()).cell("code", Cell::text(&v.code));
        let mut company_body = render(ActionLink {
            href: &v.party.path,
            body: Html::text(&v.party.name),
            ..ActionLink::default()
        })?;
        if self.columns.mode() != RowMode::Compact {
            let mut facts = vec![];
            for (key, label, value) in [
                ("tax_id", "Tax ID", &v.party.tax_id),
                (
                    "registration_number",
                    "Registration number",
                    &v.party.registration_number,
                ),
                ("email", "Email", &v.party.email),
                ("phone", "Phone", &v.party.phone),
            ] {
                let value = if v.party.restricted.iter().any(|r| r == key) {
                    render(Restricted::new(format!("vendor-{}-{key}-restricted", v.id)))?
                } else {
                    Html::text(value.as_deref().unwrap_or("—"))
                };
                facts.push(Fact {
                    title: label,
                    value,
                    ..Fact::default()
                });
            }
            let billing = match self
                .read(
                    db,
                    s,
                    if v.party.kind == "person" {
                        "core.address.person.list"
                    } else {
                        "core.address.company.list"
                    },
                    if v.party.kind == "person" {
                        json!({"person_id":v.party.id})
                    } else {
                        json!({"company_id":v.party.id})
                    },
                )
                .await
            {
                Ok(rows) => {
                    let lines = bilibi_finance_ledger::party_billing_lines(
                        &rows,
                        &self.pages.today(db, s).await?.to_string(),
                    );
                    Html::text(&if lines.is_empty() {
                        "No billing address yet".into()
                    } else {
                        lines.join(", ")
                    })
                }
                Err(Error::Forbidden | Error::Unauthorized) => render(
                    Restricted::new(format!("vendor-{}-billing-restricted", v.id))
                        .reason("Viewing addresses needs permission."),
                )?,
                Err(e) => return Err(e),
            };
            facts.push(Fact {
                title: "Billing address",
                value: billing,
                ..Fact::default()
            });
            company_body.push(&render(Fold {
                id: &format!("vendor-{}-company-details", v.id),
                title: "Company details",
                summary: "",
                open: false,
                body: render(Facts {
                    id: &format!("vendor-{}-facts", v.id),
                    items: facts,
                })?,
            })?);
        }
        row = row.slot("company", company_body);
        row = row
            .cell("owed", self.owing_cell(v.id, false))
            .cell("overdue", self.owing_cell(v.id, true));
        row = row.slot(
            "terms",
            render(InlineEdit {
                field: self.inline(
                    v,
                    "payment_terms_days",
                    "Payment terms",
                    v.payment_terms_days.to_string(),
                ),
            })?,
        );
        for (key, label, current, kind) in [
            (
                "payable_account_id",
                "Payable account",
                v.payable_account_id,
                "liability",
            ),
            (
                "expense_account_id",
                "Default expense",
                v.expense_account_id,
                "expense",
            ),
        ] {
            let choices = accounts
                .iter()
                .filter(|a| {
                    if kind == "expense" {
                        a["bill_line"] == true
                    } else {
                        a["account_type"] == kind
                    }
                })
                .map(|a| {
                    Choice::new(a["name"].as_str().unwrap_or(""), a["id"].to_string())
                        .detail(a["code"].as_str().unwrap_or(""))
                })
                .collect();
            let display = accounts
                .iter()
                .find(|a| a["id"].as_i64() == current)
                .map(|a| {
                    Html::text(&format!(
                        "{} · {}",
                        a["name"].as_str().unwrap_or(""),
                        a["code"].as_str().unwrap_or("")
                    ))
                })
                .unwrap_or_else(|| {
                    Html::text(&current.map_or_else(
                        || {
                            if kind == "liability" {
                                "Company default"
                            } else {
                                "No default"
                            }
                            .into()
                        },
                        |id| format!("Account {id}"),
                    ))
                });
            let editor = render(
                Combobox::new(format!("vendor-{}-{key}-input", v.id), key)
                    .aria_label(label)
                    .value(current.map(|i| i.to_string()).unwrap_or_default())
                    .options(choices),
            )?;
            row = row.slot(
                if kind == "liability" {
                    "payable"
                } else {
                    "expense"
                },
                render(InlineChoice {
                    field: self.inline(
                        v,
                        key,
                        label,
                        current.map(|i| i.to_string()).unwrap_or_default(),
                    ),
                    display,
                    editor,
                })?,
            );
        }
        let options = taxes
            .iter()
            .filter(|t| t["active"] == true)
            .map(|t| {
                Choice::new(t["name"].as_str().unwrap_or(""), t["id"].to_string())
                    .detail(t["code"].as_str().unwrap_or(""))
            })
            .collect();
        row = row.slot(
            "tax",
            render(InlineChoice {
                field: self.inline(
                    v,
                    "tax_code_id",
                    "Default tax",
                    v.tax_code_id.map(|id| id.to_string()).unwrap_or_default(),
                ),
                display: Html::text(
                    taxes
                        .iter()
                        .find(|t| t["id"].as_i64() == v.tax_code_id)
                        .and_then(|t| t["name"].as_str())
                        .unwrap_or("No default"),
                ),
                editor: render(
                    Combobox::new(format!("vendor-{}-tax_code_id-input", v.id), "tax_code_id")
                        .aria_label("Default tax")
                        .value(v.tax_code_id.map(|id| id.to_string()).unwrap_or_default())
                        .options(options),
                )?,
            })?,
        );
        for (col, key, label, value) in [
            (
                "bank_account",
                "bank_account_number",
                "Bank account",
                &v.bank_account_number,
            ),
            ("bank_code", "bank_code", "Bank code", &v.bank_code),
            ("payee_id", "payee_id", "Payee ID", &v.payee_id),
            ("national_id", "national_id", "National ID", &v.national_id),
        ] {
            let mut field = self.inline(v, key, label, value.clone().unwrap_or_default());
            if value.is_none() {
                field.display_value = Some("—".into());
            }
            row = row.slot(col, render(InlineEdit { field })?);
        }
        row = row.slot(
            "active",
            render(InlineChoice {
                field: self.inline(v, "active", "Status", v.active.to_string()),
                display: bilibi_ui::active_badge(v.active),
                editor: render(
                    Field::named("active")
                        .id(format!("vendor-{}-active-input", v.id))
                        .label("Status")
                        .kind(InputKind::Select)
                        .value(v.active.to_string())
                        .options(vec![
                            Choice::new("Active", "true"),
                            Choice::new("Inactive", "false"),
                        ]),
                )?,
            })?,
        );
        let relation = bilibi_finance_ledger::party_relation(
            db,
            &self.context(),
            s,
            &v.party.kind,
            v.party.id,
        )
        .await?;
        let relation = match relation {
            // Recorded is the normal case and says nothing; only a missing
            // relationship needs the person.
            bilibi_finance_ledger::PartyRelation::Recorded { .. } => Html::EMPTY,
            bilibi_finance_ledger::PartyRelation::Hidden => {
                Html::text("No access to company relationships")
            }
            bilibi_finance_ledger::PartyRelation::Missing if self.can_manage => Self::button(
                &format!("vendor-{}-relationship", v.id),
                "record_vendor_relationship",
                "Record as supplier",
                "vendor",
                &v.id.to_string(),
            )?,
            _ => Html::text("Not recorded"),
        };
        row = row.slot("relationship", relation);
        self.attach_actions(
            &v.party.kind,
            &v.party.id.to_string(),
            &v.party.name,
            &format!("payables-vendor-{}", v.id),
            &mut row,
        )?;
        Ok(row)
    }
}
