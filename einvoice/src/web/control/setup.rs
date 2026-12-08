use super::*;

impl State {
    pub(super) async fn setup_load(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let company = company(scope)?;
        let setup = self.pages.einvoice.setup(db, scope, company).await.ok();
        self.setup_state_mut().setup = setup;
        let einvoice = self.pages.einvoice.clone();
        self.setup_state_mut()
            .posting
            .load(db, &einvoice, scope, company)
            .await;
        Ok(())
    }

    pub(super) async fn setup_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
        event: &str,
    ) -> Result<()> {
        let company = company(scope)?;
        match event {
            crate::web::posting_accounts::SAVE => {
                // Without the grant the page shows no setup to put a refusal
                // beside, so the page itself says it.
                if self.allowed(db, scope, SETTINGS).await? {
                    let contracts = self.pages.contracts.clone();
                    self.setup_state_mut()
                        .posting
                        .save(db, &contracts, scope, credential, company, value)
                        .await?;
                } else {
                    self.flash = Some((
                        StatusKind::Error,
                        "Nothing was changed: you do not have permission to manage e-invoice settings."
                            .into(),
                    ));
                }
                self.load(db, scope).await?;
            }
            "test_connection" => {
                let environment = self
                    .setup_state()
                    .setup
                    .as_ref()
                    .map_or("", |s| s.environment.as_str());
                self.flash = Some(if !self.allowed(db, scope, SETTINGS).await? {
                    (
                        StatusKind::Error,
                        connection_error(&EinvoiceError::Unauthorized).into(),
                    )
                } else {
                    match self
                        .pages
                        .einvoice
                        .test_connection(db, scope, company)
                        .await
                    {
                        Ok(LoginOutcome::Succeeded) => (
                            StatusKind::Info,
                            format!(
                                "Connected: the authority accepted the {environment} credentials."
                            ),
                        ),
                        Ok(outcome) => (StatusKind::Error, connection_outcome(outcome)),
                        Err(error) => (StatusKind::Error, connection_error(&error).into()),
                    }
                });
                self.load(db, scope).await?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn setup_parts(&self, display: &DisplayContext, scope: &Scope) -> Result<Vec<Html>> {
        let edit = |id: &str, href: &str| {
            render(Button {
                id,
                href,
                body: Html::text("Edit e-invoice settings"),
                ..Button::default()
            })
        };
        let Some(s) = &self.setup_state().setup else {
            return Ok(vec![unavailable(
                "setup",
                "Setup unavailable",
                "This company's e-invoice setup cannot be read with your current access.",
            )?]);
        };
        let connection_href = settings_href(scope, &connection_keys(&s.environment));
        let certificate_href = settings_href(scope, CERTIFICATE_KEYS);
        let supplier_href = settings_href(scope, SUPPLIER_KEYS);
        let mut connection = facts(
            "einvoice-connection-facts",
            vec![
                (
                    "Environment",
                    Html::text(&crate::web::sentence(&s.environment)),
                ),
                (
                    "Client ID",
                    Html::text(if s.client_id_set { "Set" } else { "Not set" }),
                ),
                (
                    "Client secret",
                    Html::text(if s.client_secret_set {
                        "Set"
                    } else {
                        "Not set"
                    }),
                ),
                (
                    "Client secret expires",
                    Html::text(&bilibi_finance_ledger::dates::display_text(
                        s.client_secret_expires_on
                            .as_deref()
                            .unwrap_or("Not recorded"),
                    )),
                ),
            ],
        )?;
        connection.push(&edit("einvoice-connection-edit", &connection_href)?);
        connection.push(&render(Button {
            id: "einvoice-test-connection",
            event: "test_connection",
            button_type: "button",
            body: Html::text("Test connection"),
            ..Button::default()
        })?);
        let mut parts = vec![section(
            "einvoice-connection",
            "Connection",
            "",
            false,
            connection,
        )?];
        let certificate = match &s.certificate {
            CertificateSetup::Missing => render(
                EmptyState::missing(
                    "No certificate",
                    "Add the company's certificate and private key in the e-invoice settings.",
                )
                .id("einvoice-certificate-missing")
                .action(edit("einvoice-certificate-add", &certificate_href)?),
            )?,
            CertificateSetup::Unreadable => render(
                EmptyState::missing(
                    "Certificate unreadable",
                    "The stored certificate cannot be read as an X.509 certificate. Add it again.",
                )
                .id("einvoice-certificate-invalid")
                .action(edit("einvoice-certificate-replace", &certificate_href)?),
            )?,
            CertificateSetup::Facts(c) => {
                let mut html = facts(
                    "einvoice-certificate-facts",
                    vec![
                        ("Issuer", Html::text(&c.issuer_name)),
                        ("Serial number", Html::text(&c.serial_number)),
                        (
                            "TIN on certificate",
                            Html::text(c.tax_id.as_deref().unwrap_or("—")),
                        ),
                        (
                            "Registration number on certificate",
                            Html::text(c.registration_number.as_deref().unwrap_or("—")),
                        ),
                        (
                            "Valid until",
                            instant("einvoice-certificate-expiry", c.not_after, display)?,
                        ),
                        ("Days left", Html::text(&c.days_until_expiry.to_string())),
                        (
                            "Private key",
                            Html::text(if c.private_key_matches {
                                "Matches the certificate"
                            } else {
                                "Missing or does not match the certificate"
                            }),
                        ),
                        (
                            "Supplier TIN",
                            Html::text(if s.tax_id_matches_certificate {
                                "Matches the certificate"
                            } else {
                                "Differs from the certificate"
                            }),
                        ),
                    ],
                )?;
                html.push(&edit("einvoice-certificate-edit", &certificate_href)?);
                html
            }
        };
        parts.push(section(
            "einvoice-certificate",
            "Signing certificate",
            "",
            false,
            certificate,
        )?);
        if !s.expiring.is_empty() {
            let what = s
                .expiring
                .iter()
                .map(|key| {
                    if *key == "certificate" {
                        "The certificate"
                    } else {
                        "The client secret"
                    }
                })
                .collect::<Vec<_>>()
                .join(" and ");
            let description = format!(
                "{what} expires within {} days or has expired. Submissions fail once it does.",
                s.expiry_alert_days
            );
            parts.push(render(Card {
                id: "einvoice-expiry-alert",
                role: "alert",
                inner_class: "p-5 sm:p-6",
                body: render(SectionHeading {
                    id: "einvoice-expiry-heading",
                    title: "Renew soon",
                    description: &description,
                    ..SectionHeading::default()
                })?,
                ..Card::default()
            })?);
        }
        let supplier = if s.supplier_missing.is_empty() {
            let mut html = render(SupplierComplete {})?;
            html.push(&edit("einvoice-supplier-edit", &supplier_href)?);
            html
        } else {
            let missing = s
                .supplier_missing
                .iter()
                .map(|field| supplier_label(field))
                .collect::<Vec<_>>()
                .join(", ");
            render(
                EmptyState::missing(
                    "Supplier profile incomplete",
                    format!("Set {missing} in the e-invoice settings before issuing documents."),
                )
                .id("einvoice-supplier-incomplete")
                .action(edit("einvoice-supplier-complete", &supplier_href)?),
            )?
        };
        parts.push(section(
            "einvoice-supplier",
            "Supplier profile",
            "",
            false,
            supplier,
        )?);
        parts.push(section(
            crate::web::posting_accounts::ANCHOR,
            "Posting accounts",
            "A valid e-invoice with no invoice or bill behind it is posted to these accounts.",
            false,
            self.setup_state().posting.facts(&s.posting_accounts)?,
        )?);
        Ok(parts)
    }
}

fn connection_error(error: &EinvoiceError) -> &'static str {
    match error {
        EinvoiceError::MissingCredentials => {
            "Connection not tested: set the client ID and client secret for this environment first."
        }
        EinvoiceError::Unauthorized => {
            "Connection not tested: you do not have permission to manage e-invoice settings."
        }
        _ => "The connection test failed.",
    }
}

fn connection_outcome(outcome: LoginOutcome) -> String {
    match outcome {
        LoginOutcome::MissingCredentials => {
            connection_error(&EinvoiceError::MissingCredentials).into()
        }
        LoginOutcome::Refused(status) => {
            // The HTTP status is for the log, never for a person.
            let _ = status;
            "MyInvois did not accept the client ID and secret. Check both in e-invoice setup."
                .into()
        }
        LoginOutcome::RateLimited { seconds, .. } => {
            format!("The authority is limiting logins. Try again in {seconds} seconds.")
        }
        LoginOutcome::Unreachable => "The authority could not be reached. Try again later.".into(),
        _ => "The connection test failed.".into(),
    }
}

fn supplier_label(field: &str) -> &str {
    match field {
        "tax_id" => "supplier TIN",
        "registration_number" => "registration number",
        "industry_code" => "industry classification code",
        "business_activity" => "business activity",
        "address_line1" => "address line 1",
        "state_code" => "state code",
        "country_code" => "country code",
        other => other,
    }
}

const CERTIFICATE_KEYS: &str = "finance.einvoice.certificate_pem,finance.einvoice.private_key_pem,finance.einvoice.expiry_alert_days";
const SUPPLIER_KEYS: &str = "finance.einvoice.supplier.";

fn connection_keys(environment: &str) -> String {
    let environment = if environment == "production" {
        "production"
    } else {
        "sandbox"
    };
    format!(
        "finance.einvoice.environment,finance.einvoice.{environment}.client_id,finance.einvoice.{environment}.client_secret,finance.einvoice.{environment}.secret_expires_on"
    )
}

/// This company's e-invoice settings in System settings, limited to `keys`.
/// A token ending in `.` is a prefix. Commas are encoded so the list keeps them.
fn settings_href(scope: &Scope, keys: &str) -> String {
    let mut href = match scope.current_company() {
        Some(id) => format!(
            "/system/settings?company={}&module=finance/einvoice",
            id.get()
        ),
        None => "/system/settings?module=finance/einvoice".into(),
    };
    if !keys.is_empty() {
        href.push_str("&keys=");
        for byte in keys.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    href.push(byte as char)
                }
                _ => href.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    href
}

#[derive(Template)]
#[template(path = "supplier_complete.html")]
struct SupplierComplete {}
