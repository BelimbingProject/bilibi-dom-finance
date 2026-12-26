use super::*;

/// Recreate the persisted state of a pre-Workflow submission without
/// disturbing the linked journal or its live approval round.
pub(super) async fn prove(
    db: &mut bilibi_database::Db,
    ledger: &Ledger,
    manager: &Scope,
    reviewer: &Scope,
    source: &Journal,
) -> Outcome<()> {
    let id: i64 = db
        .get()
        .await?
        .query_one(
            "WITH old AS (
            INSERT INTO finance_ledger_journals
                (tenant_id,company_id,entry_date,description,currency_code,submitted_by_user_id)
            SELECT tenant_id,company_id,entry_date,description,currency_code,submitted_by_user_id
            FROM finance_ledger_journals WHERE id=$1 RETURNING id
         ), lines AS (
            INSERT INTO finance_ledger_journal_lines
                (tenant_id,company_id,journal_id,line_number,account_id,debit,credit,
                 transaction_currency_code,exchange_rate,transaction_debit,transaction_credit)
            SELECT tenant_id,company_id,old.id,line_number,account_id,debit,credit,
                   transaction_currency_code,exchange_rate,transaction_debit,transaction_credit
            FROM finance_ledger_journal_lines CROSS JOIN old WHERE journal_id=$1
         ) SELECT id FROM old",
            &[&source.id],
        )
        .await?
        .get(0);
    let before = pin(db, ledger, manager).await?;
    assert!(matches!(
        ledger.approve_journal(db, reviewer, COMPANY, id).await,
        Err(LedgerError::ApprovalRefused(_))
    ));
    assert!(matches!(
        ledger
            .reject_journal(db, reviewer, COMPANY, id, "Wrong date")
            .await,
        Err(LedgerError::ApprovalRefused(_))
    ));
    assert!(matches!(
        ledger
            .withdraw_journal(db, reviewer, COMPANY, id, None)
            .await,
        Err(LedgerError::NotSubmitter)
    ));
    let original = ledger.get_journal(db, manager, COMPANY, id).await?;
    assert_eq!(original.status, JournalStatus::Submitted);
    let withdrawn = ledger
        .withdraw_journal(db, manager, COMPANY, id, Some("Wrong date"))
        .await?;
    assert_eq!(withdrawn.status, JournalStatus::Withdrawn);
    assert_eq!(withdrawn.lines, original.lines);
    let decision = withdrawn.decision.unwrap();
    assert_eq!(decision.actor_user_id, original.submitted_by_user_id);
    assert_eq!(decision.reason.as_deref(), Some("Wrong date"));
    assert_eq!(decision.entry_id, None);
    assert_eq!(pin(db, ledger, manager).await?, before);
    assert!(matches!(
        ledger
            .withdraw_journal(db, manager, COMPANY, id, None)
            .await,
        Err(LedgerError::JournalDecided)
    ));
    Ok(())
}
