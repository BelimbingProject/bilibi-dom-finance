//! Executable page contracts on the real Payroll PageService and database.
//! These are disposable walkthrough scenarios, never unit tests or product data.
use crate::sign_in;
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Error};
use bilibi_finance_payroll::{MappingChange, Payroll, MANAGE_SETTINGS, POST_POSTINGS};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

async fn mount(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
) -> Outcome<Box<dyn LiveState<Scope, Error>>> {
    let pages = services.get::<PageService<Scope, Error>>("finance/payroll.pages")?;
    let map = HashMap::new();
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &map,
            query: &map,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
async fn event(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
    value: Value,
) -> Outcome<String> {
    let token = crate::session_token(scope);
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input: LiveInput::Event(&value),
        })
        .await?
        .html)
}
async fn refresh(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
) -> Outcome<String> {
    let token = crate::session_token(scope);
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?
        .html)
}

/// Whether the column's switch in the table tab is on. A hidden column keeps
/// its row there, so it can be shown again.
fn shown(html: &str, table: &str, column: &str) -> bool {
    html.split_once(&format!("id=\"{table}-show-{column}\""))
        .and_then(|(_, switch)| switch.split_once('>'))
        .expect("the column's switch")
        .0
        .contains("aria-checked=\"true\"")
}

fn assert_no_keys(value: &Value, forbidden: &[&str]) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                assert!(
                    !forbidden.contains(&k.as_str()),
                    "unexpected sensitive key {k} in {value}"
                );
                assert_no_keys(v, forbidden);
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_no_keys(item, forbidden);
            }
        }
        _ => {}
    }
}

pub async fn run(db: &mut Db, services: &Services, historical: i64) -> Outcome<()> {
    let payroll = services.get::<Payroll>(bilibi_finance_payroll::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let mut setup = mount(db, services, &manager, "setup").await?;
    let settings = payroll.get_settings(db, &manager, 1).await?;
    let entries = payroll.list_posting_events(db, &manager, 1).await?;
    let mut postings = mount(db, services, &manager, "postings").await?;
    let html = refresh(db, postings.as_mut(), &manager).await?;
    if !payroll.people_available() {
        assert!(html.contains("No payroll connected"));
        assert!(!html.contains("id=\"payroll-runs\""));
        for kind in ["post_run", "post_claim", "post_all_claims"] {
            let html = event(
                db,
                postings.as_mut(),
                &manager,
                json!({"type": kind, "id": "9003"}),
            )
            .await?;
            assert!(html.contains("The payroll and claims source is not installed."));
        }
    } else {
        assert!(html.contains("id=\"payroll-runs-table\""));
        assert!(html.contains("id=\"payroll-claims-table\""));
    }
    assert_eq!(payroll.list_posting_events(db, &manager, 1).await?, entries);

    // Each posting account is chosen in place; once set up, one saves alone.
    let before = payroll.list_settings_changes(db, &manager, 1).await?.len();
    let swap = json!({"type": "save_account", "field": "net_pay_account_id", "id": "", "value": settings.claims_payable_account_id.to_string()});
    let html = event(db, setup.as_mut(), &manager, swap).await?;
    assert!(html.contains("id=\"payroll-settings-net-pay\""));
    assert_eq!(
        payroll
            .get_settings(db, &manager, 1)
            .await?
            .net_pay_account_id,
        settings.claims_payable_account_id
    );
    assert_eq!(
        payroll
            .get_settings(db, &manager, 1)
            .await?
            .claims_payable_account_id,
        settings.claims_payable_account_id,
        "the other account stays as it was"
    );
    assert_eq!(
        payroll.list_settings_changes(db, &manager, 1).await?.len(),
        before + 1
    );
    let back = json!({"type": "save_account", "field": "net_pay_account_id", "id": "", "value": settings.net_pay_account_id.to_string()});
    event(db, setup.as_mut(), &manager, back).await?;
    let html = event(
        db,
        setup.as_mut(),
        &manager,
        json!({"type": "save_account", "field": "net_pay_account_id", "id": "", "value": "invalid"}),
    )
    .await?;
    assert!(html.contains("choose an account"));
    assert_eq!(payroll.get_settings(db, &manager, 1).await?, settings);

    // "+ Mapping" opens the dialog; a refusal shows beside its field, the
    // dialog stays open with what was typed, and a save closes it.
    let html = event(db, setup.as_mut(), &manager, json!({"type": "new_mapping"})).await?;
    assert!(html.contains("id=\"payroll-mapping-modal\""));
    let mut mapping = json!({"type": "save_mapping", "mapping[kind]": "component", "mapping[code]": "ui-deduction", "mapping[direction]": "deduction", "mapping[liability_account_id]": ""});
    let html = event(db, setup.as_mut(), &manager, mapping.clone()).await?;
    assert!(
        html.contains("payroll-mapping-liability_account_id-error-0") || html.contains("is needed")
    );
    assert!(html.contains("value=\"ui-deduction\""));
    assert!(html.contains("id=\"payroll-mapping-modal\""));
    // A deduction posts to a liability only: the dialog offers no expense account.
    assert!(!html.contains("id=\"payroll-mapping-expense_account_id\""));
    mapping["mapping[liability_account_id]"] = json!(settings.net_pay_account_id.to_string());
    let html = event(db, setup.as_mut(), &manager, mapping.clone()).await?;
    assert!(html.contains("Mapping ui-deduction (Deduction) saved."));
    assert!(!html.contains("id=\"payroll-mapping-modal\""));
    // An earning saves with its direction as the facade names it.
    event(db, setup.as_mut(), &manager, json!({"type": "new_mapping"})).await?;
    let expense = bilibi_finance_ledger::Ledger::list_accounts(
        &*services.get::<bilibi_finance_ledger::Ledger>(bilibi_finance_ledger::SERVICE)?,
        db,
        &manager,
        1,
    )
    .await?
    .into_iter()
    .find(|a| a.postable() && a.account_type == bilibi_finance_ledger::AccountType::Expense)
    .expect("an expense account");
    let html = event(
        db,
        setup.as_mut(),
        &manager,
        json!({"type": "save_mapping", "mapping[kind]": "component", "mapping[code]": "ui-earning", "mapping[direction]": "earning", "mapping[expense_account_id]": expense.id.to_string()}),
    )
    .await?;
    assert!(html.contains("Mapping ui-earning (Earning) saved."));
    let mapped = payroll
        .list_mappings(db, &manager, 1)
        .await?
        .into_iter()
        .find(|m| m.code == "ui-deduction")
        .unwrap();
    // A mapping's account is changed in place on its row.
    let before = payroll.list_mapping_changes(db, &manager, 1).await?.len();
    event(
        db,
        setup.as_mut(),
        &manager,
        json!({"type": "save_mapping_account", "id": mapped.id.to_string(), "field": "liability_account_id", "value": settings.claims_payable_account_id.to_string()}),
    )
    .await?;
    assert_eq!(
        payroll.list_mapping_changes(db, &manager, 1).await?.len(),
        before + 1
    );
    assert_eq!(
        payroll
            .list_mappings(db, &manager, 1)
            .await?
            .into_iter()
            .find(|m| m.id == mapped.id)
            .unwrap()
            .liability_account_id,
        Some(settings.claims_payable_account_id)
    );
    // Each of the three tables has independent arrangement state.
    let tables = [
        "payroll-mappings-table",
        "payroll-settings-changes-table",
        "payroll-mapping-changes-table",
    ];
    for (index, table) in tables.iter().enumerate() {
        let column = if index == 1 { "claims" } else { "liability" };
        let html = event(
            db,
            setup.as_mut(),
            &manager,
            json!({"type":format!("grid_{index}"), "op":"remove", "spec":column}),
        )
        .await?;
        assert!(!shown(&html, table, column));
        // Removing a same-named column cannot alter another table.
        let other = if index == 0 { tables[2] } else { tables[0] };
        assert!(shown(&html, other, "liability"));
        event(
            db,
            setup.as_mut(),
            &manager,
            json!({"type":format!("grid_{index}"), "op":"reset"}),
        )
        .await?;
    }
    // A stale page rechecks a revoked capability and writes nothing.
    let mappings_before = payroll.list_mappings(db, &manager, 1).await?;
    let changes_before = payroll.list_mapping_changes(db, &manager, 1).await?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            MANAGE_SETTINGS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    assert!(event(
        db,
        setup.as_mut(),
        &manager,
        json!({"type": "save_mapping_account", "id": mapped.id.to_string(), "field": "liability_account_id", "value": settings.net_pay_account_id.to_string()}),
    )
    .await?
    .contains("You do not have permission to do that."));
    assert_eq!(
        payroll.list_mappings(db, &manager, 1).await?,
        mappings_before
    );
    assert_eq!(
        payroll.list_mapping_changes(db, &manager, 1).await?,
        changes_before
    );
    grants
        .set_direct(db, &admin, 1, MANAGE_SETTINGS, None)
        .await?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_finance_ledger::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let html = refresh(db, setup.as_mut(), &manager).await?;
    assert!(html.contains("Account unavailable"));
    assert!(html.contains("id=\"payroll-mappings-table\""));
    grants
        .set_direct(db, &admin, 1, bilibi_finance_ledger::VIEW, None)
        .await?;

    // The reversal dialog is the confirmation. A malformed date may never
    // silently become company-local today, and the dialog stays open.
    let html = event(
        db,
        postings.as_mut(),
        &manager,
        json!({"type":"reverse", "id":historical.to_string()}),
    )
    .await?;
    assert!(html.contains("id=\"payroll-reversal-modal\""));
    let draft = json!({"type":"confirm_reversal", "reversal[reason]":"UI historical correction", "reversal[entry_date]":"not-a-date"});
    let html = event(db, postings.as_mut(), &manager, draft.clone()).await?;
    assert!(html.contains("payroll-reversal-date-error-0"));
    assert!(html.contains("id=\"payroll-reversal-modal\""));
    let mut draft = draft;
    draft["reversal[entry_date]"] = json!("2027-02-04");
    for malformed in [json!(123), json!([]), json!({}), Value::Null] {
        let mut forged = draft.clone();
        forged["reversal[entry_date]"] = malformed;
        let html = event(db, postings.as_mut(), &manager, forged).await?;
        assert!(html.contains("payroll-reversal-date-error-0"));
        assert!(payroll
            .get_posting(db, &manager, 1, historical)
            .await?
            .reversal
            .is_none());
    }
    // Cancel closes the dialog and writes nothing.
    let html = event(
        db,
        postings.as_mut(),
        &manager,
        json!({"type":"cancel_reversal"}),
    )
    .await?;
    assert!(!html.contains("id=\"payroll-reversal-modal\""));
    assert!(payroll
        .get_posting(db, &manager, 1, historical)
        .await?
        .reversal
        .is_none());
    event(
        db,
        postings.as_mut(),
        &manager,
        json!({"type":"reverse", "id":historical.to_string()}),
    )
    .await?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            POST_POSTINGS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    // The row's reversal is withheld with the grant: the submit is refused,
    // with the permission message or by the page no longer offering it.
    let withheld = event(db, postings.as_mut(), &manager, draft.clone()).await?;
    assert!(!withheld.contains("Reversed as journal"));
    assert!(payroll
        .get_posting(db, &manager, 1, historical)
        .await?
        .reversal
        .is_none());
    grants
        .set_direct(db, &admin, 1, POST_POSTINGS, None)
        .await?;
    assert!(event(db, postings.as_mut(), &manager, draft.clone())
        .await?
        .contains("Reversed as journal"));
    // A repeated submit after it closed writes nothing more.
    let count = payroll.list_posting_events(db, &manager, 1).await?.len();
    event(db, postings.as_mut(), &manager, draft).await?;
    assert_eq!(
        payroll.list_posting_events(db, &manager, 1).await?.len(),
        count
    );
    assert_eq!(
        payroll
            .get_posting(db, &manager, 1, historical)
            .await?
            .reversal
            .unwrap()
            .reason,
        "UI historical correction"
    );

    // An unpaged change history must still show the newest change past the
    // evidence page boundary. Accounts alternate so every call is a real write.
    let before = payroll.list_mapping_changes(db, &manager, 1).await?.len();
    for i in 0..501 {
        payroll
            .put_mapping(
                db,
                &manager,
                1,
                &MappingChange {
                    kind: "component".into(),
                    code: "history-boundary".into(),
                    direction: "deduction".into(),
                    expense_account_id: None,
                    liability_account_id: Some(if i % 2 == 0 {
                        settings.net_pay_account_id
                    } else {
                        settings.claims_payable_account_id
                    }),
                    reason: Some(format!("Boundary {i}")),
                },
            )
            .await?;
    }
    assert_eq!(
        payroll.list_mapping_changes(db, &manager, 1).await?.len(),
        before + 501
    );
    assert!(refresh(db, setup.as_mut(), &manager)
        .await?
        .contains("Boundary 500"));
    // #254 shared Payroll WriteHandlers: verify redacted outputs (no raw actor IDs)
    // in both preview and commit, and NotFound / redaction when payroll.view is absent.
    let actor_keys = [
        "changed_by_user_id",
        "changed_by_impersonator_id",
        "posted_by_user_id",
        "posted_by_impersonator_id",
        "reversed_by_user_id",
        "reversed_by_impersonator_id",
        "updated_by_user_id",
        "updated_by_impersonator_id",
    ];
    let preview_settings = crate::preview_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.settings.set",
        &json!({
            "company_id": 1,
            "net_pay_account_id": settings.net_pay_account_id,
            "claims_payable_account_id": settings.claims_payable_account_id,
            "reason": "Payroll preview redaction check",
        }),
    )
    .await?;
    assert_no_keys(&preview_settings, &actor_keys);
    if let Some(unreversed) = payroll
        .list_postings(db, &manager, 1)
        .await?
        .into_iter()
        .find(|p| p.reversal.is_none())
    {
        let preview_rev = crate::preview_write_operation(
            db,
            services,
            &manager,
            "finance.payroll.posting.reverse",
            &json!({
                "company_id": 1,
                "posting_id": unreversed.id,
                "reason": "Preview ledger redaction check",
            }),
        )
        .await?;
        assert_no_keys(&preview_rev, &actor_keys);
    }
    let saved_settings = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.settings.set",
        &json!({
            "company_id": 1,
            "net_pay_account_id": settings.net_pay_account_id,
            "claims_payable_account_id": settings.claims_payable_account_id,
            "reason": "Payroll agent parity check",
        }),
    )
    .await?;
    assert_no_keys(&saved_settings, &actor_keys);
    assert_eq!(
        saved_settings["result"]["settings"]["net_pay_account_id"],
        settings.net_pay_account_id
    );
    let saved_mapping = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.mapping.save",
        &json!({
            "company_id": 1,
            "kind": "component",
            "code": "history-boundary",
            "direction": "deduction",
            "liability_account_id": settings.net_pay_account_id,
            "reason": "Mapping agent parity check",
        }),
    )
    .await?;
    assert_no_keys(&saved_mapping, &actor_keys);
    assert_eq!(
        saved_mapping["result"]["mapping"]["code"],
        "history-boundary"
    );
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_finance_payroll::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let no_view_reverse_preview = crate::preview_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.posting.reverse",
        &json!({"company_id": 1, "posting_id": historical, "reason": "Missing view"}),
    )
    .await;
    let no_view_reverse = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.posting.reverse",
        &json!({"company_id": 1, "posting_id": historical, "reason": "Missing view"}),
    )
    .await;
    let no_view_settings = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.settings.set",
        &json!({
            "company_id": 1,
            "net_pay_account_id": settings.net_pay_account_id,
            "claims_payable_account_id": settings.claims_payable_account_id,
        }),
    )
    .await;
    let no_view_mapping = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.payroll.mapping.save",
        &json!({
            "company_id": 1,
            "kind": "component",
            "code": "history-boundary",
            "direction": "deduction",
            "liability_account_id": settings.net_pay_account_id,
        }),
    )
    .await;
    grants
        .set_direct(db, &admin, 1, bilibi_finance_payroll::VIEW, None)
        .await?;
    let no_view_reverse_preview = no_view_reverse_preview?;
    assert_eq!(no_view_reverse_preview["valid"], json!(false));
    assert_eq!(
        no_view_reverse_preview["results"][0]["error"]["code"],
        json!("not_found")
    );
    assert_no_keys(&no_view_reverse_preview, &actor_keys);
    assert!(
        matches!(
            no_view_reverse
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<bilibi_agent_api::Error>()),
            Some(bilibi_agent_api::Error::NotFound)
        ),
        "expected NotFound without payroll.view on already-reversed posting, got {no_view_reverse:?}"
    );
    let no_view_settings = no_view_settings?;
    assert!(no_view_settings["result"]["settings"]
        .get("net_pay_account_id")
        .is_none());
    assert!(no_view_settings["result"]["path"].is_null());
    let no_view_mapping = no_view_mapping?;
    assert!(no_view_mapping["result"]["mapping"].get("code").is_none());
    assert!(no_view_mapping["result"]["path"].is_null());
    for (op, payload, missing_source_allowed) in [
        (
            "finance.payroll.run.post",
            json!({"company_id": 1, "run_id": 999_999}),
            !payroll.people_available(),
        ),
        (
            "finance.payroll.claim.post",
            json!({"company_id": 1, "claim_id": 999_999}),
            !payroll.people_available(),
        ),
        (
            "finance.payroll.posting.reverse",
            json!({"company_id": 1, "posting_id": 999_999, "reason": "Missing posting"}),
            false,
        ),
    ] {
        let missing = crate::commit_write_operation(db, services, &manager, op, &payload).await;
        let err = missing
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<bilibi_agent_api::Error>());
        assert!(
            if missing_source_allowed {
                matches!(err, Some(bilibi_agent_api::Error::InvalidInput(_)))
            } else {
                matches!(err, Some(bilibi_agent_api::Error::NotFound))
            },
            "unexpected refusal for {op}: {missing:?}"
        );
    }
    println!(
        "Payroll UI contracts passed: People absent/no writes; accounts in place; + Mapping dialog with field refusals and only its direction's accounts; row accounts in place; independent columns; Ledger withheld; revoked settings and reversal grants; invalid date keeps the dialog; cancel/single commit; complete history past 500"
    );
    Ok(())
}
