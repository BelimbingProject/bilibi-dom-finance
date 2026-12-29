# Foreign currency revaluation

Restate open foreign-currency receivables, open foreign-currency payables and foreign-currency bank balances at a closing exchange rate on one valuation date. Preview the functional gain or loss, then post one balanced entry in the book's currency. Foreign-currency amounts do not change.

A journal in the book currency on a foreign bank account does not change the unrealized gain. Lines in the bank's currency and an open revaluation entry stay in the carrying amount. Every other book-currency line on the account stays out.

The gain account is an income account and the loss account is an expense account. Choose them on Foreign currency revaluation before posting. The exchange rate type is one the company already uses. A missing rate for any open foreign currency posts nothing.

One valuation date is posted once. A date with nothing to revalue is not stored, so it can be used later. The run can also post the reversing entry on day 1 of the next period. A closed or locked period refuses the valuation date even when controlled bookkeeping is off. A date before the first fiscal year is refused on the valuation date and on the reversal date, whether or not controlled bookkeeping is on. That valuation date shows the ledger message and does not also ask to open the next period. A date after the last period is allowed only when controlled bookkeeping is off. The reversal's first day must fall in an open period. A run that does not reverse is refused when a later valuation date is already posted, and when an earlier run has a scheduled reversal after this date, so the same gain or loss is not counted twice.

A debit balance on a bill reduces the payable, even if only a rounding difference remains in the book currency. When a document leaves ageing, the next revaluation offsets any remaining unrealised gain or loss on the original control account. The offset retains the last rate as evidence. Until that run or a scheduled reversal, the adjustment remains on the control account.

A posted run and its lines are kept as recorded. Correct a run by the reversal, or by posting a later date, rather than by editing it.

## Authorization

`finance.revaluation.view` reads the runs, the preview and the auditor evidence. `finance.revaluation.post` posts a run. Posting also needs `finance.ledger.entries.post`, because the ledger entry is posted in the same transaction, and the view keys of Receivables, Payables, Bank reconciliation and the Ledger, because those facades authorize the open balances and the rate. `finance.revaluation.settings.manage` chooses the gain and loss accounts.

## Pages

Foreign currency revaluation (`/finance/revaluation`) lists posted runs and holds the gain and loss accounts. Revalue opens the one dialog: preview, then post. A run's page is `/finance/revaluation/runs/{id}`.

## Agent operations

`finance.revaluation.settings.get`, `finance.revaluation.settings.save`, `finance.revaluation.preview`, `finance.revaluation.run.list`, `finance.revaluation.run.get` and `finance.revaluation.run.post`. A page uses the same operations.

## Evidence

`evidence_datasets` and `evidence_page` export `settings`, `run` and `run_line` for the auditor pack when the reader holds `finance.revaluation.view`. The full pack includes them. The ledger-and-reports pack names revaluation among the sources it leaves out.
