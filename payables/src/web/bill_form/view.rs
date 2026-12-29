//! How the bill form is drawn: its fields, lines, taxes and totals.
use super::super::fx;
use super::*;

impl BillForm {
    pub(super) fn body(&self) -> Result<String> {
        let book_units = self.units.ok_or(Error::Internal)?;
        let units = self.doc_units().unwrap_or(book_units);
        let doc_currency = self.doc_currency();
        let d = &self.draft;
        let field = |key: &str, element: &str, label: &str, value: &str| {
            Field::in_form(PREFIX, key)
                .id(format!("payables-record-{element}"))
                .label(self.fill.label(key, label))
                .value(value)
                .errors(self.errors_for(&format!("payables-record-{element}")))
        };
        let suppliers = if self.note {
            None
        } else {
            Some(
                Combobox::new("payables-record-vendor", format!("{PREFIX}[vendor]"))
                    .label(self.fill.label("vendor", "Supplier"))
                    .aria_label("Supplier")
                    .attrs(bilibi_ui::Attrs {
                        required: true,
                        aria_label: Some("Supplier".into()),
                        ..bilibi_ui::Attrs::default()
                    })
                    .value(&d.vendor)
                    .options(
                        self.suppliers
                            .iter()
                            .map(|v| Choice::new(&v.party.name, v.id.to_string()).detail(&v.code))
                            .collect(),
                    )
                    .errors(self.errors_for("payables-record-vendor")),
            )
        };
        let party: Vec<Field> = vec![];
        let source_facts = match (&self.source, self.note) {
            (Some(b), true) => {
                let supplier = if b.party.code.is_empty() {
                    b.party.name.clone()
                } else {
                    format!("{} · {}", b.party.name, b.party.code)
                };
                let mut items = vec![
                    plain("Supplier", &supplier),
                    plain(
                        "Bill",
                        &format!(
                            "{} · {}",
                            f::number(b.document_number),
                            f::optional(&b.party_document_number)
                        ),
                    ),
                    plain(
                        "Bill date",
                        &bilibi_finance_ledger::dates::display(b.document_date),
                    ),
                    plain(
                        "Still owed",
                        &b.outstanding.map_or_else(
                            || "—".into(),
                            |m| format!("{} {}", m.display(units), b.currency_code),
                        ),
                    ),
                ];
                if b.currency_code != b.book_currency_code {
                    items.push(plain("Currency", &b.currency_code));
                    items.push(plain(
                        "Exchange rate",
                        &fx::format_rate_pair(
                            b.exchange_rate,
                            &b.currency_code,
                            &b.book_currency_code,
                        ),
                    ));
                }
                Some(render(Facts {
                    id: "payables-record-bill-facts",
                    items,
                })?)
            }
            _ => None,
        };
        let currency_picker = if self.note {
            None
        } else {
            Some(
                Combobox::new("payables-record-currency", format!("{PREFIX}[currency]"))
                    .label(self.fill.label("currency", "Currency"))
                    .aria_label("Currency")
                    .value(doc_currency)
                    .options(fx::currency_choices(&self.currencies))
                    .errors(self.errors_for("payables-record-currency")),
            )
        };
        let mut document = vec![
            field(
                "number",
                "number",
                if self.note {
                    "Supplier credit note number"
                } else {
                    "Supplier invoice number"
                },
                &d.number,
            ),
            field("date", "date", "Date", &d.date)
                .kind(InputKind::Date)
                .required(),
            {
                let due = field("due", "due", "Due date", &d.due).kind(InputKind::Date);
                if self.note {
                    due.hint("Leave empty to use the document date.")
                } else {
                    due
                }
            },
            field("description", "description", "Description", &d.description),
        ];
        if !self.note && self.is_foreign() {
            let hint = if d.rate_note.is_empty() {
                format!("1 {doc_currency} = ? {}", self.currency)
            } else {
                d.rate_note.clone()
            };
            document.insert(
                3,
                field(
                    "exchange_rate",
                    "exchange-rate",
                    &format!("Exchange rate ({doc_currency} → {})", self.currency),
                    &d.exchange_rate,
                )
                .attr("inputmode", "decimal")
                .attr("data-debounce", "400")
                .hint(hint),
            );
        }
        if !self.note {
            document[0] = document[0].clone().required();
        }
        let account_choices: Vec<Choice> = self
            .accounts
            .choices
            .iter()
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect();
        let tax_choices: Vec<Choice> = self
            .taxes
            .iter()
            .map(|t| {
                Choice::new(
                    format!("{} · {} ({}%)", t.code, t.name, t.rate.normalize()),
                    t.id.to_string(),
                )
            })
            .collect();
        let mut lines = Vec::new();
        for (index, l) in d.lines.iter().enumerate() {
            let at = |part: &str| format!("payables-record-line-{}-{part}", l.id);
            let line_field = |part: &str, key: &str, label: &str, value: &str| {
                Field::in_form(PREFIX, &format!("line_{}_{key}", l.id))
                    .id(at(part))
                    .label(label)
                    .value(value)
                    .errors(self.errors_for(&at(part)))
            };
            lines.push(LineView {
                number: index + 1,
                dom_id: format!("payables-record-line-{}", l.id),
                description: line_field(
                    "description",
                    "description",
                    "Description",
                    &l.description,
                )
                .required(),
                account: Combobox::new(at("account"), format!("{PREFIX}[line_{}_account]", l.id))
                    .label("Account")
                    .value(l.account.clone())
                    .options(account_choices.clone())
                    .placeholder("Search accounts")
                    .hint(self.account_warning(l))
                    .errors(self.errors_for(&at("account"))),
                tax: line_field("tax", "tax", "Tax code", &l.tax)
                    .kind(InputKind::Select)
                    .prompt("No tax")
                    .options(tax_choices.clone()),
                tariff: line_field("tariff", "tariff", "Tariff code", &l.tariff)
                    .attr("maxlength", "32"),
                order: l.order_note(),
                quantity: l.order_line.map(|_| {
                    line_field("quantity", "quantity", "Quantity", &l.quantity)
                        .attr("inputmode", "decimal")
                        .attr("data-debounce", "400")
                        .required()
                        .hint(l.quantity_note(&d.lines[..index]).unwrap_or_default())
                }),
                amount: line_field("amount", "amount", "Amount", &l.amount)
                    .attr("inputmode", "decimal")
                    .attr("data-debounce", "400")
                    .required()
                    .hint(l.amount_note(doc_currency, units).unwrap_or_default()),
                dimensions: self
                    .dimensions
                    .iter()
                    .map(|offer| {
                        let selected = l.tags.get(&offer.id).map(String::as_str).unwrap_or("");
                        let mut options: Vec<Choice> = offer
                            .values
                            .iter()
                            .map(|value| {
                                Choice::new(&value.name, value.id.to_string()).detail(&value.code)
                            })
                            .collect();
                        if !selected.is_empty()
                            && options.iter().all(|choice| choice.value != selected)
                        {
                            options.insert(0, Choice::new(selected, selected));
                        }
                        Combobox::new(
                            at(&format!("dim-{}", offer.id)),
                            format!("{PREFIX}[line_{}_dim_{}]", l.id, offer.id),
                        )
                        .label(&offer.name)
                        .aria_label(&offer.name)
                        .placeholder("None")
                        .options(options)
                        .value(selected)
                        .errors(self.errors_for(&at(&format!("dim-{}", offer.id))))
                    })
                    .collect(),
                remove: if d.lines.len() > 1 || l.order_line.is_some() {
                    Some(render(Button {
                        id: &at("remove"),
                        button_type: "button",
                        event: "remove_line",
                        name: "line",
                        value: &l.id.to_string(),
                        body: Html::text("Remove"),
                        ..Button::default()
                    })?)
                } else {
                    None
                },
            });
        }
        let add_line = if d.lines.len() < MAX_LINES {
            Some(render(AddMore::new(
                "payables-record-add-line",
                "Add a line",
                "add_line",
            ))?)
        } else {
            None
        };
        let mut taxes = Vec::new();
        let worked = self.worked(&self.stated());
        let totals = match &worked {
            Some(worked) => {
                let money = |d: Decimal| Money::new(d, units).map_err(|_| Error::Internal);
                let shown = |m: Money| format!("{} {doc_currency}", m.display(units));
                let lines = self.worked(&BTreeMap::new());
                let codes = worked.codes();
                for code in &codes {
                    let own = money(lines.as_ref().map_or(Decimal::ZERO, |l| l.tax_of(*code)))?;
                    let own_text = own.shown(units);
                    let typed = d.taxes.get(code);
                    let name = self.taxes.iter().find(|t| t.id == *code);
                    let label = match name {
                        Some(name) if codes.len() > 1 => format!("Tax {}", name.code),
                        _ => "Tax".to_owned(),
                    };
                    let mut tax = field(
                        &format!("tax_{code}"),
                        &format!("tax-{code}"),
                        &label,
                        typed.unwrap_or(&own_text),
                    )
                    .attr("inputmode", "decimal")
                    .attr("data-debounce", "400")
                    .attr("placeholder", &own_text);
                    if typed.is_some_and(|typed| typed.trim() != own_text) {
                        tax = tax.hint(format!("The lines come to {}.", own.display(units)));
                    }
                    taxes.push(tax);
                    taxes.push(
                        Field::in_form(PREFIX, &format!("tax_{code}_shown"))
                            .id(format!("payables-record-tax-{code}-shown"))
                            .kind(InputKind::Hidden)
                            .attr("data-filled-value", "")
                            .value(&own_text),
                    );
                }
                let total = money(worked.net + worked.tax())?;
                let mut items = vec![plain("Net", &shown(money(worked.net)?))];
                if codes.len() != 1 {
                    items.push(plain("Tax", &shown(money(worked.tax())?)));
                }
                items.push(plain(
                    if worked.complete {
                        "Total"
                    } else {
                        "Total so far"
                    },
                    &shown(total),
                ));
                if self.is_foreign() {
                    if let Ok(rate) =
                        crate::currency::parse_rate_text(&d.exchange_rate, "exchange_rate")
                    {
                        if let Ok(func) = crate::currency::convert_to_functional(
                            total.amount(),
                            rate,
                            book_units,
                            "exchange_rate",
                        ) {
                            items.push(plain(
                                "Book equivalent",
                                &format!("{} {}", func.display(book_units), self.currency),
                            ));
                        }
                    }
                }
                Some(render(Facts {
                    id: "payables-record-totals",
                    items,
                })?)
            }
            None => None,
        };
        let summary = if self.submitted && !self.errors.is_empty() {
            let mut summary = ErrorSummary::new("payables-record-errors");
            for (path, message) in &self.errors {
                if let Some((element, label)) = self.locate(path) {
                    summary.push(element, error_sentence(&label, message));
                }
            }
            Some(render(summary)?)
        } else {
            None
        };
        let notice = self
            .notice
            .as_ref()
            .map(|message| {
                render(Alert {
                    kind: StatusKind::Error,
                    id: "payables-record-notice",
                    body: Html::text(message),
                    ..Alert::default()
                })
            })
            .transpose()?;
        let told = self
            .told
            .as_ref()
            .map(|message| {
                render(Alert {
                    kind: StatusKind::Info,
                    id: "payables-record-told",
                    body: Html::text(message),
                    ..Alert::default()
                })
            })
            .transpose()?;
        let replaces = match (&self.source, self.note, self.correcting) {
            (Some(old), false, Some(_)) => Some(format!("Saving replaces draft #{}.", old.id)),
            _ => None,
        };
        let no_accounts = self
            .accounts
            .choices
            .is_empty()
            .then_some("Needs accounts in the chart and permission to read the ledger.");
        let mut save = render(Button {
            id: "payables-record-cancel",
            button_type: "button",
            event: "cancel_record",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        save.push(&render(Button {
            id: "payables-record-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text("Save draft"),
            ..Button::default()
        })?);
        let save = f::actions(save)?;
        View {
            summary,
            notice,
            told,
            order_picker: self.order_picker().map(render).transpose()?,
            replaces,
            fill: self.fill.view()?,
            before: if self.uploads.is_some() {
                [
                    ("number", &d.number),
                    ("date", &d.date),
                    ("due", &d.due),
                    ("vendor", &d.vendor),
                    ("currency", &d.currency),
                    ("exchange_rate", &d.exchange_rate),
                ]
                .into_iter()
                .map(|(key, value)| {
                    Field::in_form(PREFIX, &format!("{key}_before"))
                        .kind(InputKind::Hidden)
                        .attr("data-filled-value", "")
                        .value(value)
                })
                .collect()
            } else {
                vec![]
            },
            invoice_file: self.uploads.as_ref().map(|uploads| {
                uploads
                    .input(INVOICE_FILE, "payables-record-file")
                    .hint("Choose a PDF or photo up to 8 MiB.")
                    .wrapper_class("mb-0")
            }),
            suppliers,
            party,
            source_facts,
            currency_picker,
            document,
            lines,
            add_line,
            no_accounts,
            taxes,
            totals,
            save,
            party_heading: if self.note { "Bill" } else { "Supplier" },
            document_heading: if self.note { "Debit note" } else { "Invoice" },
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

fn plain(title: &'static str, value: &str) -> Fact<'static> {
    Fact {
        title,
        value: Html::text(value),
        ..Fact::default()
    }
}

struct LineView {
    number: usize,
    dom_id: String,
    order: Option<String>,
    description: Field,
    account: Combobox,
    tax: Field,
    tariff: Field,
    quantity: Option<Field>,
    amount: Field,
    dimensions: Vec<Combobox>,
    remove: Option<Html>,
}

#[derive(Template)]
#[template(path = "bill_form.html")]
struct View<'a> {
    fill: Option<fill::FillView>,
    before: Vec<Field>,
    invoice_file: Option<bilibi_ui::FileInput<'a>>,
    summary: Option<Html>,
    notice: Option<Html>,
    told: Option<Html>,
    order_picker: Option<Html>,
    replaces: Option<String>,
    suppliers: Option<Combobox>,
    party: Vec<Field>,
    source_facts: Option<Html>,
    currency_picker: Option<Combobox>,
    document: Vec<Field>,
    lines: Vec<LineView>,
    add_line: Option<Html>,
    no_accounts: Option<&'static str>,
    taxes: Vec<Field>,
    totals: Option<Html>,
    save: Html,
    party_heading: &'static str,
    document_heading: &'static str,
}
