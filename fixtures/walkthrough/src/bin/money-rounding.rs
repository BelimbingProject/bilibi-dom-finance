//! Money is rounded one way everywhere (Bilibi ADR 48), proved through the
//! facades and contracts on an empty disposable database:
//! `DATABASE_URL=… cargo run -p bilibi-finance-walkthrough-fixture --bin money-rounding`.
//! Every figure is printed with the one it must be, and all the differences
//! are listed at the end instead of stopping at the first.
use bilibi_agent_api::{plans::PlannedOperation, Handler, Registry};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_database::Db;
use bilibi_finance_einvoice::{Authority, Draft, Einvoice, PayloadOptions};
use bilibi_finance_ledger::{
    AccountType, Ledger, Money, NewAccount, NewExchangeRate, NewExchangeRateType,
};
use bilibi_finance_payables::{
    DocumentLineInput, NewDocument, NewTaxCode, Payables, Settings, SettingsInput, TaxAmountInput,
    TaxCodeDetails,
};
use bilibi_finance_receivables::{Receivables, TaxOptions};
use bilibi_finance_sst::{MappingInput, Pins, RegistrationInput, Sst, TaxType};
use bilibi_finance_walkthrough_fixture::{
    clearance::{buyer, production_status, save},
    install,
    multi_currency_payables::render_page,
    payables::approve_then_post,
    sign_in, vendors, without_step_up, COMPANY,
};
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::{date, Date};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::Arc;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn d(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("fixture decimal")
}

/// The figures seen so far, and those that were not what they must be.
#[derive(Default)]
struct Checks {
    seen: usize,
    wrong: Vec<String>,
}
impl Checks {
    /// Compared as written, so `103` is not `103.00`.
    fn text(&mut self, label: &str, got: &str, must: &str) {
        self.record(label, got.to_owned(), must.to_owned(), got == must);
    }
    fn same(&mut self, label: &str, got: impl Display, must: impl Display) {
        let (got, must) = (got.to_string(), must.to_string());
        let equal = match (got.parse::<Decimal>(), must.parse::<Decimal>()) {
            (Ok(got), Ok(must)) => got == must,
            _ => got == must,
        };
        self.record(label, got, must, equal);
    }
    fn record(&mut self, label: &str, got: String, must: String, equal: bool) {
        self.seen += 1;
        println!("  {} {label}: {got}", if equal { "ok   " } else { "WRONG" });
        if !equal {
            self.wrong.push(format!("{label}: {got}, must be {must}"));
        }
    }
}

struct Proof<'a> {
    services: &'a Services,
    manager: Scope,
    approver: Scope,
    ar: Arc<Receivables>,
    ap: Arc<Payables>,
    einvoice: Arc<Einvoice>,
    sst: Arc<Sst>,
    invoices: i64,
    notes: i64,
    receipts: i64,
    customer: i64,
    vendor: i64,
    bank: i64,
    expense: i64,
    /// Sales tax codes by rate.
    six: i64,
    eight: i64,
    /// Purchase tax codes by rate.
    bill_six: i64,
    bill_eight: i64,
}

type Issued = bilibi_finance_receivables::Document;

impl Proof<'_> {
    async fn issue(&self, db: &mut Db, input: Value) -> Outcome<Issued> {
        let draft = self
            .ar
            .create_draft(db, &self.manager, COMPANY, &input)
            .await?;
        Ok(self
            .ar
            .issue_document(db, &self.manager, COMPANY, draft.id)
            .await?)
    }

    fn invoice(&self, day: &str, lines: &[(&str, &str, &str, Option<i64>)]) -> Value {
        json!({"kind":"invoice","series_id":self.invoices,"customer_id":self.customer,"issue_date":day,
            "lines":lines.iter().map(|(name, quantity, price, tax)| json!({
                "description":name,"quantity":quantity,"unit_price":price,"tax_code_id":tax})).collect::<Vec<_>>()})
    }

    async fn credit(
        &self,
        db: &mut Db,
        invoice: i64,
        day: &str,
        (name, quantity, price, tax): (&str, &str, &str, Option<i64>),
    ) -> Outcome<Issued> {
        self.issue(
            db,
            json!({"kind":"credit_note","series_id":self.notes,"customer_id":self.customer,
                "credited_document_id":invoice,"issue_date":day,"description":"Returned goods",
                "lines":[{"description":name,"quantity":quantity,"unit_price":price,"tax_code_id":tax}]}),
        )
        .await
    }

    async fn owed(&self, db: &Db, id: i64) -> Outcome<Decimal> {
        Ok(self
            .ar
            .get_document(db, &self.manager, COMPANY, id)
            .await?
            .outstanding
            .map(Money::amount)
            .unwrap_or_default())
    }

    fn bill(
        &self,
        number: &str,
        day: Date,
        lines: &[(&str, i64)],
        stated: Option<(i64, &str)>,
    ) -> NewDocument {
        let money = |text: &str| {
            Money::parse(
                text,
                bilibi_finance_ledger::MinorUnits::new(2).expect("two"),
            )
            .expect("fixture money")
        };
        NewDocument {
            vendor_id: Some(self.vendor),
            party_document_number: Some(number.into()),
            document_date: day,
            due_date: None,
            currency_code: None,
            exchange_rate: None,
            description: None,
            lines: lines
                .iter()
                .map(|(amount, tax)| DocumentLineInput {
                    tariff_code: None,
                    description: "Printing".into(),
                    account_id: self.expense,
                    amount: money(amount),
                    tax_code_id: Some(*tax),
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    dimensions: Vec::new(),
                })
                .collect(),
            tax_lines: stated.map(|(tax_code_id, amount)| {
                vec![TaxAmountInput {
                    tax_code_id,
                    tax_amount: money(amount),
                }]
            }),
        }
    }

    async fn read(&self, db: &Db, key: &str, input: Value) -> Outcome<Value> {
        let registry = self.services.get::<Registry>("base/agent_api.registry")?;
        let operation = PlannedOperation {
            key: key.into(),
            input,
        };
        let Handler::Read(handler) = registry
            .operations
            .get(key)
            .ok_or_else(|| format!("no operation {key}"))?
            .definition
            .handler
        else {
            return Err(format!("{key} is not a read").into());
        };
        let client = db.get().await?;
        Ok(handler
            .call(&**client, &self.manager, &operation.input)
            .await?
            .envelope(key)["result"]
            .clone())
    }

    async fn started(&self, db: &Db, document: &Issued) -> Outcome<Value> {
        Ok(self
            .read(
                db,
                "finance.einvoice.document.prefill",
                json!({"company_id":COMPANY,"source":{"module":"finance/receivables","record":format!("document:{}", document.id)}}),
            )
            .await?["draft"]
            .clone())
    }

    /// The e-invoice a person gets by starting one from `document` and only
    /// filling in what the record does not hold, at `rate` when they change it.
    async fn einvoice(
        &self,
        db: &mut Db,
        document: &Issued,
        rate: Option<&str>,
    ) -> Outcome<bilibi_finance_einvoice::DocumentView> {
        let mut draft = self.started(db, document).await?;
        if let Some(rate) = rate {
            draft["exchange_rate"] = json!(rate);
        }
        for line in draft["lines"].as_array_mut().into_iter().flatten() {
            line["classification_code"] = json!("022");
            if line["tax_type"].is_null() {
                line["tax_type"] = json!("02");
            }
        }
        draft["issued_at"] =
            json!(jiff::Timestamp::from_second(jiff::Timestamp::now().as_second())?.to_string());
        let mut draft: Draft = serde_json::from_value(draft)?;
        draft.buyer = Some(buyer());
        Ok(self
            .einvoice
            .issue_document(db, &self.manager, COMPANY, &draft)
            .await?)
    }

    /// Issues an e-invoice for `document` and checks it carries its figures.
    async fn carries(
        &self,
        db: &mut Db,
        checks: &mut Checks,
        label: &str,
        document: &Issued,
    ) -> Outcome<()> {
        println!(
            "  {label}: invoiced {} + tax {} = {} at {}",
            document.subtotal.amount(),
            document.tax_total.amount(),
            document.total.amount(),
            document.exchange_rate.unwrap_or_default().normalize()
        );
        match self.einvoice(db, document, None).await {
            Ok(sent) => {
                let sent = sent.document;
                checks.same(
                    &format!("{label}: e-invoice amount before tax"),
                    sent.tax_exclusive_amount,
                    document.subtotal.amount(),
                );
                checks.same(
                    &format!("{label}: e-invoice tax"),
                    sent.tax_amount,
                    document.tax_total.amount(),
                );
                checks.same(
                    &format!("{label}: e-invoice total"),
                    sent.payable_amount,
                    document.total.amount(),
                );
                let payload = Einvoice::authority()
                    .payload(
                        &sent,
                        &PayloadOptions {
                            version: "1.0",
                            signing_key: None,
                        },
                        sent.issued_at,
                    )
                    .map_err(|e| format!("{e:?}"))?;
                let payload = String::from_utf8(payload.bytes)?;
                let payable = payload
                    .split("\"PayableAmount\":[{\"_\":")
                    .nth(1)
                    .and_then(|rest| rest.split(',').next())
                    .unwrap_or("missing");
                checks.text(
                    &format!("{label}: total as the authority reads it"),
                    payable,
                    &sent.payable_amount.to_string(),
                );
                if let Some(rate) = sent.exchange_rate {
                    checks.same(
                        &format!("{label}: e-invoice rate"),
                        rate,
                        document.exchange_rate.unwrap_or_default().normalize(),
                    );
                }
            }
            Err(refusal) => checks.same(
                &format!("{label}: e-invoice"),
                format!("refused, {refusal:?}"),
                "issued",
            ),
        }
        Ok(())
    }

    async fn purchases(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== Purchases: tax on each rounded line, or as the supplier printed it");
        let day = date(2026, 2, 2);
        let three = [
            ("10.10", self.bill_eight),
            ("10.10", self.bill_eight),
            ("10.10", self.bill_eight),
        ];
        let sold = self
            .issue(
                db,
                self.invoice(
                    "2026-02-02",
                    &[("Printing", "1", "10.10", Some(self.eight)); 3],
                ),
            )
            .await?;
        let bought = self
            .ap
            .create_bill(
                db,
                &self.manager,
                COMPANY,
                &self.bill("LINES-1", day, &three, None),
            )
            .await?;
        checks.same("3 x 10.10 at 8% sold, tax", sold.tax_total.amount(), "2.43");
        checks.same(
            "3 x 10.10 at 8% bought, tax",
            bought.total_tax.amount(),
            "2.43",
        );
        let printed = self
            .ap
            .create_bill(
                db,
                &self.manager,
                COMPANY,
                &self.bill("LINES-2", day, &three, Some((self.bill_eight, "2.42"))),
            )
            .await?;
        checks.same(
            "the same bill with 2.42 printed on it, tax",
            printed.total_tax.amount(),
            "2.42",
        );

        println!("\n== Debit notes: the last one takes what is left of the bill");
        for (number, stated) in [
            ("PARTS-1", None),
            ("PARTS-2", Some((self.bill_six, "0.22"))),
        ] {
            let bill = self
                .ap
                .create_bill(
                    db,
                    &self.manager,
                    COMPANY,
                    &self.bill(number, day, &[("3.75", self.bill_six)], stated),
                )
                .await?;
            let bill = approve_then_post(
                db,
                &self.ap,
                &self.approver,
                &self.manager,
                COMPANY,
                bill.id,
            )
            .await?;
            let mut taken = Decimal::ZERO;
            for part in 1..=3 {
                let mut input = self.bill(
                    &format!("{number}-DN{part}"),
                    day,
                    &[("1.25", self.bill_six)],
                    None,
                );
                input.vendor_id = None;
                match self
                    .ap
                    .create_debit_note(db, &self.manager, COMPANY, bill.id, &input)
                    .await
                {
                    Ok(note) => {
                        let note = approve_then_post(
                            db,
                            &self.ap,
                            &self.approver,
                            &self.manager,
                            COMPANY,
                            note.id,
                        )
                        .await?;
                        println!(
                            "  {number} note {part}: {} + {}",
                            note.total_net.amount(),
                            note.total_tax.amount()
                        );
                        taken += note.total.amount();
                    }
                    Err(refusal) => println!("  {number} note {part}: refused, {refusal}"),
                }
            }
            checks.same(
                &format!("three notes of a third of a {} bill", bill.total.amount()),
                taken,
                bill.total.amount(),
            );
        }
        Ok(())
    }

    async fn credits(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== Credit notes: the last one takes what is left of the invoice");
        let one = ("Bracket", "1", "1.25", Some(self.six));
        let invoice = self
            .issue(
                db,
                self.invoice("2026-02-03", &[("Bracket", "3", "1.25", Some(self.six))]),
            )
            .await?;
        let mut taken = Decimal::ZERO;
        for part in 1..=3 {
            match self.credit(db, invoice.id, "2026-02-04", one).await {
                Ok(note) => {
                    let started = self.started(db, &note).await?;
                    checks.same(
                        &format!("note {part}: tax its e-invoice starts with"),
                        started["lines"][0]["tax_amount"].as_str().unwrap_or("0.08"),
                        note.tax_total.amount(),
                    );
                    println!(
                        "  note {part}: {} + {}",
                        note.subtotal.amount(),
                        note.tax_total.amount()
                    );
                    taken += note.total.amount();
                }
                Err(refusal) => println!("  note {part}: refused, {refusal}"),
            }
        }
        checks.same(
            "three returns of one, on 3 x 1.25 at 6%",
            taken,
            invoice.total.amount(),
        );
        checks.same(
            "still owed after all is returned",
            self.owed(db, invoice.id).await?,
            "0",
        );
        // The line's own amount rounds too: 3 x 0.335 is 1.01 (1.005), and one is 0.34.
        let invoice = self
            .issue(
                db,
                self.invoice("2026-02-03", &[("Washer", "3", "0.335", None)]),
            )
            .await?;
        let mut taken = Decimal::ZERO;
        for part in 1..=3 {
            match self
                .credit(db, invoice.id, "2026-02-04", ("Washer", "1", "0.335", None))
                .await
            {
                Ok(note) => taken += note.total.amount(),
                Err(refusal) => println!("  washer note {part}: refused, {refusal}"),
            }
        }
        checks.same(
            "three returns of one, on 3 x 0.335",
            taken,
            invoice.total.amount(),
        );
        // A credit note that is not a return keeps plain arithmetic.
        let invoice = self
            .issue(
                db,
                self.invoice("2026-02-03", &[("Bracket", "3", "1.25", Some(self.six))]),
            )
            .await?;
        let note = self
            .credit(
                db,
                invoice.id,
                "2026-02-04",
                ("Goodwill", "1", "1.00", Some(self.six)),
            )
            .await?;
        checks.same("goodwill of 1.00 at 6%", note.total.amount(), "1.06");
        Ok(())
    }

    async fn fiscal(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== E-invoices: the invoice's own figures, rate and decimals");
        for (currency, price, rate) in [
            ("JPY", "103", "0.03"),
            ("JPY", "102", "0.03"),
            ("KWD", "1.235", "15.2"),
            ("USD", "10.01", "4.72"),
            ("USD", "100000", "4.723456789"),
            ("MYR", "10.10", "1"),
        ] {
            let mut input = self.invoice(
                "2026-02-05",
                &[("Consulting", "1", price, Some(self.eight))],
            );
            input["currency_code"] = json!(currency);
            if currency != "MYR" {
                input["exchange_rate"] = json!(rate);
            }
            let document = self.issue(db, input).await?;
            self.carries(db, checks, &format!("{currency} {price} at 8%"), &document)
                .await?;
        }
        let mut input = self.invoice("2026-02-05", &[("Export", "1", "103", Some(self.eight))]);
        input["currency_code"] = json!("JPY");
        input["exchange_rate"] = json!("0.03");
        let document = self.issue(db, input).await?;
        let sent = self.einvoice(db, &document, None).await?.document;
        let page = self
            .einvoice
            .evidence_page(db, &self.manager, COMPANY, "line", None, None)
            .await?;
        let exported = page
            .rows
            .iter()
            .find(|row| row["document_id"] == sent.id)
            .and_then(|row| row["tax_currency_amount"].as_str())
            .ok_or("the line's tax in MYR was not exported")?;
        checks.same(
            "JPY 8 of tax at 0.03, line exported in MYR",
            exported,
            "0.24",
        );
        checks.same(
            "the same, on its e-invoice's line",
            sent.lines[0].tax_currency_amount.unwrap_or_default(),
            "0.24",
        );
        // Another rate would report another tax than the invoice posted.
        let mut input = self.invoice("2026-02-05", &[("Sample", "1", "10.01", Some(self.eight))]);
        input["currency_code"] = json!("USD");
        input["exchange_rate"] = json!("4.72");
        let document = self.issue(db, input).await?;
        let refusal = match self.einvoice(db, &document, Some("4.7201")).await {
            Ok(_) => "issued".into(),
            Err(refusal) => format!("{refusal:?}"),
        };
        println!("  at 4.7201 instead of 4.72: {refusal}");
        checks.same(
            "another rate names the one to use",
            refusal.contains("exchange_rate") && refusal.contains("4.72,"),
            true,
        );
        // Every one-line price from 0.01 to 1.50 at a rate that rounds badly.
        let (mut sent, mut refused) = (0, 0);
        for cents in 1..=150 {
            let price = Decimal::new(cents, 2).to_string();
            let mut input =
                self.invoice("2026-02-05", &[("Sample", "1", &price, Some(self.eight))]);
            input["currency_code"] = json!("USD");
            input["exchange_rate"] = json!("4.72");
            let document = self.issue(db, input).await?;
            match self.einvoice(db, &document, None).await {
                Ok(_) => sent += 1,
                Err(_) => refused += 1,
            }
        }
        println!("  USD 0.01 to 1.50 at 4.72: {sent} issued, {refused} refused");
        checks.same("USD 0.01 to 1.50, e-invoices refused", refused, "0");
        Ok(())
    }

    fn payload(sent: &bilibi_finance_einvoice::Document) -> Outcome<Value> {
        let payload = Einvoice::authority()
            .payload(
                sent,
                &PayloadOptions {
                    version: "1.0",
                    signing_key: None,
                },
                sent.issued_at,
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(serde_json::from_slice(&payload.bytes)?)
    }

    /// The tax of `sent` in MYR as the authority reads it: the document's,
    /// then its lines' added up.
    fn myr_tax(sent: &bilibi_finance_einvoice::Document) -> Outcome<(Decimal, Decimal)> {
        let payload = Self::payload(sent)?;
        let tax = |of: &Value| -> Outcome<Decimal> {
            Ok(of["TaxTotal"][0]["TaxAmount"][0]["_"].to_string().parse()?)
        };
        let invoice = &payload["Invoice"][0];
        let mut lines = Decimal::ZERO;
        for line in invoice["InvoiceLine"].as_array().ok_or("no lines")? {
            lines += tax(line)?;
        }
        Ok((tax(invoice)?, lines))
    }

    /// Check the actual MyInvois lines, since a false discount leaves the
    /// amount payable unchanged.
    async fn source_prices(&self, db: &mut Db) -> Outcome<()> {
        // Use the fixture's recorded validation for the original, so the
        // partial credit can reference it without sending anything.
        let saved = save(
            db,
            self.services,
            &self.approver,
            Target::Company(OrganisationId::new(COMPANY)?),
            "finance.einvoice.environment",
            json!("production"),
        )
        .await?;
        assert_eq!(saved, "stored");
        let mut input = self.invoice(
            "2026-02-05",
            &[
                ("Inclusive", "1", "106", Some(self.six)),
                ("Exclusive", "3", "0.335", None),
                ("Bulk", "20000", "10", Some(self.six)),
                ("Small", "1", "0.09", Some(self.six)),
            ],
        );
        for index in [0, 2, 3] {
            input["lines"][index]["price_includes_tax"] = json!(true);
        }
        let invoice = self.issue(db, input).await?;
        let draft = self.started(db, &invoice).await?;
        assert_eq!(draft["lines"][0]["unit_price"], "100");
        assert_eq!(draft["lines"][3]["tax_amount"], "0.01");
        let sent = self.einvoice(db, &invoice, None).await?.document;
        let payload = Self::payload(&sent)?;
        let amount = |value: &Value| d(&value[0]["_"].to_string());
        let lines = &payload["Invoice"][0]["InvoiceLine"];
        for (index, price) in ["100", "0.335", "9.433963", "0.08"].iter().enumerate() {
            let line = &lines[index];
            let posted = &invoice.lines[index];
            assert!(line.get("AllowanceCharge").is_none(), "{line}");
            assert_eq!(amount(&line["Price"][0]["PriceAmount"]), d(price));
            assert_eq!(
                amount(&line["ItemPriceExtension"][0]["Amount"]),
                posted.amount.amount()
            );
            assert_eq!(amount(&line["LineExtensionAmount"]), posted.amount.amount());
            assert_eq!(
                amount(&line["TaxTotal"][0]["TaxAmount"]),
                posted.tax_amount.amount()
            );
        }
        assert_eq!(sent.payable_amount, invoice.total.amount());
        production_status(db, sent.id, "valid").await?;
        // Three units at 0.335 posted as 1.01. The second one takes 0.33.
        let part = ("Exclusive", "1", "0.335", None);
        self.credit(db, invoice.id, "2026-02-06", part).await?;
        let note = self.credit(db, invoice.id, "2026-02-06", part).await?;
        let sent = self.einvoice(db, &note, None).await?.document;
        let payload = Self::payload(&sent)?;
        let line = &payload["Invoice"][0]["InvoiceLine"][0];
        assert!(line.get("AllowanceCharge").is_none(), "{line}");
        assert_eq!(amount(&line["Price"][0]["PriceAmount"]), d("0.33"));
        assert_eq!(amount(&line["LineExtensionAmount"]), d("0.33"));
        println!("  MyInvois prices exclude tax and partial credits carry no invented allowances");
        Ok(())
    }

    async fn tax_in_myr(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== Tax in MYR: converted as the books convert it, not line by line");
        let day = date(2026, 4, 7);
        let mut input = self.invoice(
            "2026-04-07",
            &[("Sticker", "1", "1.00", Some(self.eight)); 3],
        );
        input["currency_code"] = json!("USD");
        input["exchange_rate"] = json!("4.72");
        let document = self.issue(db, input).await?;
        checks.same(
            "3 lines of USD 0.08 at 4.72, books",
            document.functional_tax_total.amount(),
            "1.13",
        );
        let declared: Decimal = self
            .ar
            .tax_totals(
                db,
                &self.manager,
                COMPANY,
                &TaxOptions {
                    from: Some(day),
                    to: Some(day),
                    ..Default::default()
                },
            )
            .await?
            .iter()
            .map(|total| total.tax_amount)
            .sum();
        checks.same("the same, as SST reads it", declared, "1.13");
        let sent = self.einvoice(db, &document, None).await?.document;
        let (total, lines) = Self::myr_tax(&sent)?;
        checks.same("the same, on its e-invoice", total, "1.13");
        checks.same("the same, over the e-invoice's lines", lines, "1.13");

        let mut alone = self.started(db, &document).await?;
        alone["source"] = Value::Null;
        alone["code_number"] = json!("ALONE-1");
        alone["issued_at"] =
            json!(jiff::Timestamp::from_second(jiff::Timestamp::now().as_second())?.to_string());
        for line in alone["lines"].as_array_mut().into_iter().flatten() {
            line["classification_code"] = json!("022");
            line["tax_type"] = json!("02");
        }
        let mut alone: Draft = serde_json::from_value(alone)?;
        alone.buyer = Some(buyer());
        let sent = self
            .einvoice
            .issue_document(db, &self.manager, COMPANY, &alone)
            .await?
            .document;
        checks.same(
            "the same lines with no source record",
            Self::myr_tax(&sent)?.0,
            "1.13",
        );
        Ok(())
    }

    /// An e-invoice of `source` with `lines` of (amount, rate, tax): a sale
    /// (`01`) or a self-billed purchase (`11`).
    async fn issue_source(
        &self,
        db: &mut Db,
        kind: &str,
        source: Value,
        foreign: Option<(&str, Decimal)>,
        code: &str,
        lines: &[(&str, &str, &str)],
    ) -> Outcome<Result<bilibi_finance_einvoice::Document, String>> {
        let mut draft: Draft = serde_json::from_value(json!({
            "document_type": kind,
            "code_number": code,
            "currency_code": foreign.map_or("MYR", |(currency, _)| currency),
            "exchange_rate": foreign.map(|(_, rate)| rate.normalize().to_string()),
            "lines": lines.iter().map(|(amount, rate, tax)| json!({
                "description": "Printing", "classification_code": "022", "quantity": "1",
                "unit_price": amount, "tax_type": "02", "tax_rate": rate, "tax_amount": tax,
            })).collect::<Vec<_>>(),
            "source": source,
        }))?;
        let mut party = buyer();
        if kind == "11" {
            party.industry_code = Some("47111".into());
            party.business_activity = Some("Retail".into());
            draft.supplier = Some(party);
        } else {
            draft.buyer = Some(party);
        }
        Ok(self
            .einvoice
            .issue_document(db, &self.manager, COMPANY, &draft)
            .await
            .map(|view| view.document)
            .map_err(|refusal| format!("{refusal:?}")))
    }

    async fn self_billed(
        &self,
        db: &mut Db,
        bill: &bilibi_finance_payables::Document,
        code: &str,
        lines: &[(&str, &str, &str)],
    ) -> Outcome<Result<bilibi_finance_einvoice::Document, String>> {
        let source = json!({"module": "finance/payables",
            "record": format!("document:{}", bill.id), "ledger_entry_id": bill.entry_id});
        let foreign = (bill.currency_code != "MYR")
            .then_some((bill.currency_code.as_str(), bill.exchange_rate));
        self.issue_source(db, "11", source, foreign, code, lines)
            .await
    }

    async fn posted(
        &self,
        db: &mut Db,
        input: &NewDocument,
    ) -> Outcome<bilibi_finance_payables::Document> {
        let bill = self
            .ap
            .create_bill(db, &self.manager, COMPANY, input)
            .await?;
        Ok(approve_then_post(
            db,
            &self.ap,
            &self.approver,
            &self.manager,
            COMPANY,
            bill.id,
        )
        .await?)
    }

    async fn self_billing(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== Self-billed e-invoices: the bill's own tax at each rate");
        let day = date(2026, 4, 8);
        let bill = self
            .posted(
                db,
                &self.bill(
                    "SELF-1",
                    day,
                    &[("100", self.bill_eight), ("100", self.bill_six)],
                    None,
                ),
            )
            .await?;
        for (label, code, lines) in [
            (
                "tax taken out of the amount",
                "SELF-BAD-1",
                [("90", "8", "18"), ("100", "6", "6")],
            ),
            (
                "tax moved between rates",
                "SELF-BAD-2",
                [("100", "8", "6"), ("100", "6", "8")],
            ),
        ] {
            let refusal = match self.self_billed(db, &bill, code, &lines).await? {
                Ok(_) => "issued".into(),
                Err(refusal) => refusal,
            };
            println!("  {label}: {refusal}");
            checks.same(
                &format!("{label} is refused at the lines"),
                refusal.contains("\"lines\"") && refusal.contains("Tax at "),
                true,
            );
        }
        let sent = self
            .self_billed(
                db,
                &bill,
                "SELF-GOOD-1",
                &[("100", "8", "8"), ("100", "6", "6")],
            )
            .await?;
        checks.same(
            "the bill's own split is issued with its tax",
            sent.map_or_else(|refusal| refusal, |sent| sent.tax_amount.to_string()),
            "14.00",
        );
        let mut foreign = self.bill("SELF-2", day, &[("1.00", self.bill_eight); 3], None);
        foreign.currency_code = Some("USD".into());
        foreign.exchange_rate = Some(d("4.72"));
        let bill = self.posted(db, &foreign).await?;
        let books: Decimal = bill
            .tax_lines
            .iter()
            .map(|tax| tax.functional_tax_amount.amount())
            .sum();
        checks.same("USD bill of 3 x 0.08 tax, books", books, "1.13");
        match self
            .self_billed(db, &bill, "SELF-GOOD-2", &[("1.00", "8", "0.08"); 3])
            .await?
        {
            Ok(sent) => checks.same("the same, self-billed", Self::myr_tax(&sent)?.0, "1.13"),
            Err(refusal) => checks.same("the same, self-billed", refusal, "issued"),
        }
        Ok(())
    }

    /// A record without tax lines is held to its total, and the tax the
    /// e-invoice states is still converted once at each rate.
    async fn untaxed_sources(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== E-invoices of records without tax lines: held to the total");
        let day = date(2026, 4, 8);
        let mut plain = self.bill("PLAIN-1", day, &[("1.08", self.bill_eight); 3], None);
        for line in &mut plain.lines {
            line.tax_code_id = None;
        }
        plain.currency_code = Some("USD".into());
        plain.exchange_rate = Some(d("4.72"));
        let bill = self.posted(db, &plain).await?;
        checks.same("USD bill of 3 x 1.08, no tax code", bill.tax_lines.len(), 0);
        let refusal = self
            .self_billed(db, &bill, "PLAIN-BAD", &[("1.01", "8", "0.08"); 3])
            .await?
            .map_or_else(|refusal| refusal, |_| "issued".into());
        checks.same(
            "another total is refused",
            refusal.contains("recognises 3.24 USD"),
            true,
        );
        match self
            .self_billed(db, &bill, "PLAIN-GOOD", &[("1.00", "8", "0.08"); 3])
            .await?
        {
            Ok(sent) => {
                let (total, lines) = Self::myr_tax(&sent)?;
                checks.same("its self-billed tax of 3 x USD 0.08, in MYR", total, "1.13");
                checks.same("the same, over the lines", lines, "1.13");
            }
            Err(refusal) => checks.same("its self-billed e-invoice", refusal, "issued"),
        }

        let invoice = self
            .issue(
                db,
                self.invoice("2026-04-08", &[("Consulting", "1", "54.00", None)]),
            )
            .await?;
        let payment = self
            .ar
            .record_payment(
                db,
                &self.manager,
                COMPANY,
                &json!({"series_id":self.receipts,"customer_id":self.customer,
                    "payment_date":day.to_string(),"amount":"54.00","deposit_account_id":self.bank,
                    "allocations":[{"document_id":invoice.id,"amount":"54.00"}]}),
            )
            .await?;
        let source = json!({"module": "finance/receivables",
            "record": format!("payment:{}", payment.id), "ledger_entry_id": payment.ledger_entry_id});
        let refusal = self
            .issue_source(
                db,
                "01",
                source.clone(),
                None,
                "PAID-BAD",
                &[("36.00", "8", "18.00")],
            )
            .await?
            .map_or_else(|refusal| refusal, |_| "issued".into());
        checks.same(
            "another tax than amount times rate is refused at its line",
            refusal.contains("lines[0].tax_amount") && refusal.contains("must be 2.88"),
            true,
        );
        let sent = self
            .issue_source(db, "01", source, None, "PAID-1", &[("50.00", "8", "4.00")])
            .await?;
        checks.same(
            "a receipt of 54.00 is issued with its tax",
            sent.map_or_else(|refusal| refusal, |sent| sent.tax_amount.to_string()),
            "4.00",
        );

        // Only a bill the person may not view asks for access.
        let bill = self
            .posted(
                db,
                &self.bill("HIDDEN-1", day, &[("100", self.bill_eight)], None),
            )
            .await?;
        let grants = self.services.get::<Grants>("base/authz.grants")?;
        for (label, given, access) in [
            ("a bill the person may not view", Direct::Deny, true),
            (
                "the same bill once they may",
                Direct::Allow(Reach::All),
                false,
            ),
        ] {
            grants
                .set_direct(
                    db,
                    &self.approver,
                    1,
                    bilibi_finance_payables::VIEW,
                    Some(given),
                )
                .await?;
            let answer = self
                .self_billed(db, &bill, "HIDDEN-1", &[("100", "8", "8")])
                .await?
                .map_or_else(|refusal| refusal, |_| "issued".into());
            println!("  {label}: {answer}");
            checks.same(
                &format!("{label}: asks for access"),
                answer.contains("ask for access"),
                access,
            );
            checks.same(&format!("{label}: issued"), answer == "issued", !access);
        }
        Ok(())
    }

    /// What the Tax field of the Bills dialog holds.
    fn tax_field(html: &str, code: i64) -> String {
        let id = format!("id=\"payables-record-tax-{code}\"");
        html.split('<')
            .find(|tag| tag.contains(&id))
            .and_then(|tag| tag.split("value=\"").nth(1))
            .and_then(|rest| rest.split('"').next())
            .unwrap_or("missing")
            .to_owned()
    }

    async fn bill_form(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== The bill form's Tax field: a typed figure until its lines change");
        let day = date(2026, 4, 9);
        let pages = self
            .services
            .get::<PageService<Scope, bilibi_database::Error>>("finance/payables.pages")?;
        for (number, saved) in [("FORM-1", "2.42"), ("FORM-2", "2.40")] {
            let draft = self
                .ap
                .create_bill(
                    db,
                    &self.manager,
                    COMPANY,
                    &self.bill(
                        number,
                        day,
                        &[("10.10", self.bill_eight); 3],
                        Some((self.bill_eight, saved)),
                    ),
                )
                .await?;
            let query = HashMap::from([("correct".to_owned(), draft.id.to_string())]);
            let html = render_page(
                db,
                self.services,
                &self.manager,
                "bills",
                HashMap::new(),
                query.clone(),
            )
            .await?;
            checks.same(
                &format!("a draft saved with {saved} opens with"),
                Self::tax_field(&html, self.bill_eight),
                saved,
            );
            let mut page = pages
                .0
                .mount(PageRequest {
                    db,
                    scope: Some(&self.manager),
                    operation: "bills",
                    path: &HashMap::new(),
                    query: &query,
                    body: &[],
                    framed: false,
                })
                .await?
                .ok_or("bills live page")?;
            page.update(LiveRequest {
                db,
                scope: &self.manager,
                credential: "",
                input: LiveInput::Refresh,
            })
            .await?;
            let tax = self.bill_eight;
            let account = self.expense.to_string();
            let edit = |kind: &str, first: &str, typed: &str, filled: &str| {
                let mut event = json!({"type":kind,
                    "bill[description]": "April printing",
                    format!("bill[tax_{tax}]"): typed,
                    format!("bill[tax_{tax}_shown]"): filled});
                for (line, amount) in [(1, first), (2, "10.10"), (3, "10.10")] {
                    event[format!("bill[line_{line}_description]")] = json!("Printing");
                    event[format!("bill[line_{line}_account]")] = json!(account);
                    event[format!("bill[line_{line}_amount]")] = json!(amount);
                    event[format!("bill[line_{line}_tax]")] = json!(tax.to_string());
                }
                event
            };
            let mut steps = vec![(
                "then its description changes",
                edit("edit", "10.10", saved, "2.43"),
                saved,
            )];
            let mut carried = saved;
            if number == "FORM-2" {
                carried = "2.41";
                steps.push((
                    "then a person types 2.41",
                    edit("edit", "10.10", carried, "2.43"),
                    carried,
                ));
            }
            steps.push((
                "then a line becomes 1000",
                edit("edit", "1000", carried, "2.43"),
                "81.62",
            ));
            for (label, event, must) in steps {
                let updated = page
                    .update(LiveRequest {
                        db,
                        scope: &self.manager,
                        credential: "",
                        input: LiveInput::Event(&event),
                    })
                    .await?;
                checks.same(label, Self::tax_field(&updated.html, tax), must);
            }

            // Another copy of the draft, saved with only its description changed.
            let mut page = pages
                .0
                .mount(PageRequest {
                    db,
                    scope: Some(&self.manager),
                    operation: "bills",
                    path: &HashMap::new(),
                    query: &query,
                    body: &[],
                    framed: false,
                })
                .await?
                .ok_or("bills live page")?;
            page.update(LiveRequest {
                db,
                scope: &self.manager,
                credential: "",
                input: LiveInput::Refresh,
            })
            .await?;
            let event = edit("save", "10.10", saved, "2.43");
            page.update(LiveRequest {
                db,
                scope: &self.manager,
                // The session `sign_in` opened for the manager.
                credential: "walkthrough-1-1",
                input: LiveInput::Event(&event),
            })
            .await?;
            let replaced = db
                .get()
                .await?
                .query_one(
                    "SELECT id FROM finance_payables_documents WHERE company_id=$1 AND party_document_number=$2 AND status='draft'",
                    &[&COMPANY, &number],
                )
                .await?
                .get::<_, i64>(0);
            let kept = self
                .ap
                .get_document(db, &self.manager, COMPANY, replaced)
                .await?;
            checks.same(
                "another copy saved with only its description changed",
                format!(
                    "{} {}",
                    replaced != draft.id,
                    kept.description.unwrap_or_default()
                ),
                "true April printing",
            );
            checks.same("its saved tax", kept.total_tax.amount(), saved);
        }
        Ok(())
    }

    async fn payment_basis(&self, db: &mut Db, checks: &mut Checks) -> Outcome<()> {
        println!("\n== SST on the payment basis: receipts declare the tax charged, no more");
        self.sst
            .register(
                db,
                &self.manager,
                COMPANY,
                &RegistrationInput {
                    service_tax_number: Some("W10-2601-00000002".into()),
                    period_start: Some(date(2026, 1, 1)),
                    period_months: Some(1),
                    reason: Some("Registered".into()),
                    ..Default::default()
                },
            )
            .await?;
        self.sst
            .map_tax_code(
                db,
                &self.manager,
                COMPANY,
                &MappingInput {
                    source: "receivables".into(),
                    tax_code_id: self.eight,
                    box_key: Some("11d".into()),
                    reason: Some("Service tax at 8%".into()),
                },
            )
            .await?;
        self.sst
            .map_tax_code(
                db,
                &self.manager,
                COMPANY,
                &MappingInput {
                    source: "receivables".into(),
                    tax_code_id: self.six,
                    box_key: None,
                    reason: Some("Not reported here".into()),
                },
            )
            .await?;
        let mut invoices = Vec::new();
        for _ in 0..2 {
            invoices.push(
                self.issue(
                    db,
                    self.invoice(
                        "2026-06-01",
                        &[("Consulting", "1", "100", Some(self.eight))],
                    ),
                )
                .await?,
            );
        }
        let mut declared = (Decimal::ZERO, Decimal::ZERO);
        for month in [7, 8, 9] {
            for invoice in &invoices {
                self.ar
                    .record_payment(
                        db,
                        &self.manager,
                        COMPANY,
                        &json!({"series_id":self.receipts,"customer_id":self.customer,
                            "payment_date":date(2026, month, 10).to_string(),"amount":"36",
                            "deposit_account_id":self.bank,
                            "allocations":[{"document_id":invoice.id,"amount":"36"}]}),
                    )
                    .await?;
            }
            let figures = self
                .sst
                .preview_return(
                    db,
                    &self.manager,
                    COMPANY,
                    TaxType::ServiceTax,
                    date(2026, month, 1),
                    Pins::default(),
                )
                .await?;
            let shown = figures
                .boxes
                .iter()
                .find(|b| b.key == "11d")
                .ok_or("box 11d")?;
            let (value, tax) = (
                shown.taxable_amount.unwrap_or_default(),
                shown.tax_amount.unwrap_or_default(),
            );
            let rows: Decimal = figures
                .sources
                .iter()
                .filter(|s| s.box_key.as_deref() == Some("11d"))
                .map(|s| s.tax_amount)
                .sum();
            println!("  2026-{month:02}: value {value}, tax {tax}, rows under it {rows}");
            checks.same(&format!("2026-{month:02}: rows under the box"), rows, tax);
            declared.0 += value;
            declared.1 += tax;
        }
        checks.same("value declared over three returns", declared.0, "200");
        checks.same("tax declared over three returns", declared.1, "16");

        let invoice = self
            .issue(
                db,
                self.invoice(
                    "2026-10-01",
                    &[("Consulting", "1", "100", Some(self.eight))],
                ),
            )
            .await?;
        let receipt = json!({"series_id":self.receipts,"customer_id":self.customer,
            "payment_date":"2026-10-10","amount":"108","deposit_account_id":self.bank,
            "allocations":[{"document_id":invoice.id,"amount":"108"}]});
        let wrong = self
            .ar
            .record_payment(db, &self.manager, COMPANY, &receipt)
            .await?;
        self.ar
            .reverse_payment(
                db,
                &self.manager,
                COMPANY,
                wrong.id,
                &json!({"reversal_date":"2026-11-10","reason":"Entered wrongly"}),
            )
            .await?;
        // The invoice stays paid until the reversal's date, so the receipt can
        // only be entered again from that date.
        let early = self
            .ar
            .record_payment(db, &self.manager, COMPANY, &receipt)
            .await;
        checks.same(
            "entered again before its reversal is refused",
            early.is_err_and(|refusal| {
                format!("{refusal:?}").contains("owes less than the allocated amount")
            }),
            true,
        );
        let mut again = receipt.clone();
        again["payment_date"] = json!("2026-11-10");
        self.ar
            .record_payment(db, &self.manager, COMPANY, &again)
            .await?;
        let mut together = Decimal::ZERO;
        for (month, must) in [(10, "8"), (11, "0")] {
            let tax = self
                .sst
                .preview_return(
                    db,
                    &self.manager,
                    COMPANY,
                    TaxType::ServiceTax,
                    date(2026, month, 1),
                    Pins::default(),
                )
                .await?
                .boxes
                .iter()
                .find(|b| b.key == "11d")
                .ok_or("box 11d")?
                .tax_amount
                .unwrap_or_default();
            checks.same(
                &format!("2026-{month:02}: receipt reversed and entered again, tax"),
                tax,
                must,
            );
            together += tax;
        }
        checks.same("the same, both months together", together, "8");
        Ok(())
    }
}

async fn setup<'a>(db: &mut Db, services: &'a Services) -> Outcome<Proof<'a>> {
    without_step_up(services)?;
    let installed = install(db, services).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let admin = sign_in(db, services, 1, 4).await?;
    for user in [1, 4] {
        for capability in bilibi_finance_ledger::CAPABILITIES
            .into_iter()
            .chain(bilibi_finance_receivables::CAPABILITIES)
            .chain(bilibi_finance_payables::CAPABILITIES)
            .chain(bilibi_finance_einvoice::CAPABILITIES)
            .chain(bilibi_finance_sst::CAPABILITIES)
            .chain([
                bilibi_company::VIEW,
                "admin.person.view",
                "admin.address.view",
            ])
        {
            grants
                .set_direct(
                    db,
                    &admin,
                    user,
                    capability,
                    Some(Direct::Allow(Reach::All)),
                )
                .await?;
        }
    }
    let manager = sign_in(db, services, 1, 1).await?;
    let approver = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let ap = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .ok_or_else(|| format!("account {code}"))
    };
    let mut fx = Vec::new();
    for (code, name, kind) in [
        ("4900", "Realized FX gain", AccountType::Income),
        ("6900", "Realized FX loss", AccountType::Expense),
    ] {
        fx.push(
            ledger
                .create_account(db, &manager, COMPANY, &NewAccount::new(code, name, kind))
                .await?
                .id,
        );
    }
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot"),
        )
        .await?;
    // Rates of the day, which no invoice below was billed at.
    for (currency, rate) in [("USD", "4.7"), ("JPY", "0.0305"), ("KWD", "15.1")] {
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: currency.into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 1, 1),
                    rate: d(rate),
                    source: Some("walkthrough".into()),
                    note: None,
                },
            )
            .await?;
    }
    ar.configure(
        db,
        &manager,
        COMPANY,
        &json!({"receivable_account_id":account("1100")?,"income_account_id":account("4000")?,
            "realized_fx_gain_account_id":fx[0],"realized_fx_loss_account_id":fx[1],
            "invoice_layout":{"address":"12 Market Way, Kuala Lumpur"}}),
    )
    .await?;
    let mut series = Vec::new();
    for (code, kind) in [("RI", "invoice"), ("RC", "credit_note"), ("RP", "payment")] {
        series.push(
            ar.create_series(
                db,
                &manager,
                COMPANY,
                &json!({"code":code,"name":code,"kind":kind,"prefix":format!("{code}-"),"number_width":4}),
            )
            .await?
            .id,
        );
    }
    let customer = ar
        .create_customer(
            db,
            &manager,
            COMPANY,
            &json!({"record_kind":"company","record_id":22,"payment_terms_days":30}),
        )
        .await?
        .id;
    ap.put_settings(
        db,
        &manager,
        COMPANY,
        &SettingsInput {
            settings: Settings {
                payable_account_id: account("2000")?,
                quantity_tolerance: None,
                price_tolerance: None,
                realized_fx_gain_account_id: Some(fx[0]),
                realized_fx_loss_account_id: Some(fx[1]),
                supplier_advance_account_id: None,
            },
            reason: Some("Rounding walkthrough".into()),
        },
    )
    .await?;
    let tax = account("2100")?;
    let (mut sold, mut bought) = (Vec::new(), Vec::new());
    for rate in ["6", "8"] {
        sold.push(
            ar.create_tax_code(
                db,
                &manager,
                COMPANY,
                &json!({"code":format!("S{rate}"),"name":format!("Tax {rate}%"),"rate":rate,"account_id":tax}),
            )
            .await?
            .id,
        );
        bought.push(
            ap.create_tax_code(
                db,
                &manager,
                COMPANY,
                &NewTaxCode {
                    code: format!("P{rate}"),
                    details: TaxCodeDetails {
                        name: format!("Tax {rate}%"),
                        rate: rate.into(),
                        account_id: tax,
                        active: true,
                        reason: None,
                    },
                },
            )
            .await?
            .id,
        );
    }
    let vendor = vendors::vendor(db, services, &manager, COMPANY, "round-sup", "Printer").await?;
    let target = Target::Company(OrganisationId::new(COMPANY)?);
    for (key, value) in [
        ("environment", "sandbox"),
        ("supplier.name", "Walkthrough One Sdn Bhd"),
        ("supplier.tax_id", "C2584563222"),
        ("supplier.registration_type", "BRN"),
        ("supplier.registration_number", "201901234567"),
        ("supplier.industry_code", "46510"),
        ("supplier.business_activity", "Wholesale trade"),
        ("supplier.phone", "+60355550101"),
        ("supplier.address_line1", "10 Jalan Utama"),
        ("supplier.city", "Kuala Lumpur"),
        ("supplier.state_code", "14"),
        ("supplier.country_code", "MYS"),
    ] {
        let key = format!("finance.einvoice.{key}");
        let saved = save(db, services, &approver, target, &key, json!(value)).await?;
        if saved != "stored" {
            return Err(format!("{key}: {saved}").into());
        }
    }
    Ok(Proof {
        services,
        einvoice: services.get::<Einvoice>(bilibi_finance_einvoice::SERVICE)?,
        sst: services.get::<Sst>(bilibi_finance_sst::SERVICE)?,
        invoices: series[0],
        notes: series[1],
        receipts: series[2],
        customer,
        vendor,
        bank: account("1000")?,
        expense: account("5000")?,
        six: sold[0],
        eight: sold[1],
        bill_six: bought[0],
        bill_eight: bought[1],
        manager,
        approver,
        ar,
        ap,
    })
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let services = bilibi_finance_walkthrough_fixture::services(&pool, &modules)?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    let proof = setup(db, &services).await?;
    let mut checks = Checks::default();
    proof.purchases(db, &mut checks).await?;
    proof.credits(db, &mut checks).await?;
    proof.fiscal(db, &mut checks).await?;
    proof.tax_in_myr(db, &mut checks).await?;
    proof.self_billing(db, &mut checks).await?;
    proof.untaxed_sources(db, &mut checks).await?;
    proof.bill_form(db, &mut checks).await?;
    proof.payment_basis(db, &mut checks).await?;
    proof.source_prices(db).await?;
    if !checks.wrong.is_empty() {
        return Err(format!(
            "{} of {} figures are wrong:\n  {}",
            checks.wrong.len(),
            checks.seen,
            checks.wrong.join("\n  ")
        )
        .into());
    }
    println!("\nmoney-rounding: all {} figures are right", checks.seen);
    Ok(())
}
