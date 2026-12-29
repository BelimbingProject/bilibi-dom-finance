# Consolidation

Keep the groups of companies that Finance reports as one, each member company's ownership share and consolidation method, and the elimination entries that the group's adjustment company holds.

## Start here

Open **Consolidation** under Bookkeeping. Create a group with a name and the parent label its reporting tree starts from, then add the member companies. A group is the tenant's record, so every company of the tenant can be a member, and a person with a role but no company desk can still keep it.

Flag one fully consolidated member as the group's **adjustment company**, open its adjustment book from the group, and keep the elimination templates and entries there. The group card links to **Eliminations** and the **Intercompany check**.

## Keep in mind

A group and its elimination book are the tenant's records. Keeping them needs no company desk.

The consolidated profit and loss and balance sheet are built in [Reports](../reports/README.md#consolidated-group-reports), which reads a group through `finance.consolidation.group.get`; the elimination entries stay readable through `finance.consolidation.elimination.list`. The intercompany check reads the same entries and is described below.

Module ID: `finance/consolidation`, crate `bilibi-finance-consolidation`. The module owns the group and member tables, and the elimination book, template, template-line, entry and entry-line tables, declared by the migrations `finance-consolidation-001-groups`, `finance-consolidation-002-eliminations` and `finance-consolidation-003-template-roles`. A group has a name (unique in the tenant), a parent label, and members. A member names a company of the same tenant, one consolidation method and an ownership share. At most one member of a group is flagged as its adjustment company, the member that holds eliminations and group adjustments.

## The group model

| Part | Meaning |
| --- | --- |
| Group | The reporting unit: `name` is the group's own name, `parent_label` is the top of its reporting tree (for example `Orchard Holdings`). |
| Member | A company of the tenant consolidated into the group. |
| Method | `full` adds all of the company's figures; `equity` brings an associate in through share of results. |
| Share | A percentage stored to four decimal places: exactly 100 for `full`, above 0 and at most 100 for `equity`. |
| Adjustment company | One member at most, flagged as the company that holds eliminations and group adjustments. It is always fully consolidated. |

All member companies must belong to the group's tenant; the database enforces it with a foreign key to `companies (tenant_id, id)`, and one company appears once in a group. Removing a member deletes its row, unless elimination entries name it; the audit trail keeps the change.

## The elimination book

Opening a group's adjustment book records it once, owned by the group's adjustment company, and prefills nine elimination templates. Its currency comes from Core's currency list; when that list is not installed, the person gives a three-letter code and its decimal places. Every amount is held at the book's minor units with the ledger's `Money`, so an amount finer than the currency allows is refused, never rounded.

An entry has lines. Each line carries an account code, a side (debit or credit), an amount above zero, and the **counterpart company**: a member of the same group, chosen from a list, never typed as free text. The entry must balance (its debits equal its credits), so a template that does not fit the month is corrected line by line, not saved unbalanced.

### Templates

A template is one elimination category with its account lines. Every group edits its own copy: the name, whether it is active, and each line's account code, side and intercompany-check role. Lines can be added and removed, so a group fixes its own account list. A line's role says what the intercompany check compares it as: a company's income or expense, its receivable or payable, or not a pair account (equity, investment, tax). Each starter line has a role. Set the role of a new or edited line in the template editor.

| Category | Account pairs |
| --- | --- |
| Intercompany rental | Debit 4530, 4531; credit 5410, 6210, 6211 |
| Intercompany land rental | Debit 4532; credit 1260 |
| Intercompany accounting fee | Debit 4210; credit 6310 |
| Intercompany dividend | Debit 4540, 2135; credit 3300, 1180 |
| Investment in subsidiary against share capital | Debit 3100; credit 1270 |
| Non-controlling interest | Debit 3400; credit 3410 |
| Associate (equity method) | Debit 4550; credit 1271 |
| Intercompany amount due from/(to) | Credit 1131, 1132, 1133, 1134; debit 2111, 2112, 2113, 2114 |
| Intercompany sales and cost of sales/purchases | Debit 4110; credit 5110, 5120, 5130 |

These account codes are examples. Match them to the group's chart before preparing entries. Each line records the counterpart separately, and a second person approves the entry.

### A month's entries

1. **Prepare entry** on a template: choose the month and a description, then add the lines. A line names one of the template's lines, a counterpart company and an amount; a template line may appear on several lines, each with its own counterpart and amount, or on none. Each line also picks its side, which starts as the template line's side. This is how a voucher of 7 to 20 lines across several companies is recorded.
2. **Repeat a month** copies the latest earlier month's entries into a chosen month. It follows the current template's account codes and sides, and keeps last month's amounts and counterparts only where the template line still exists. A template that already has an entry in that month is skipped, so a month is never duplicated.
3. A prepared entry waits. A second person with `finance.consolidation.approve` posts it; the preparer cannot post their own entry, and impersonation counts both ways.
4. An approver can **Discard** a prepared entry with a reason. The entry is kept as discarded and its month is free for a corrected one.
5. A posted entry is corrected by **Prepare reversal**, which creates the opposite entry as a prepared one; a different person posts it, as with any entry. The original is then reversed and links to it. Neither entry is ever edited or deleted.

## The intercompany check

`/finance/consolidation/{group}/intercompany` reads a run of months of a group's elimination entries and lists every company pair on them, so the two sides can be compared before an elimination posts. Each row names the template, the companies on each side and one of two checks:

| Check | First side | Second side | Difference |
| --- | --- | --- | --- |
| Income / expense | Company A's income | Company B's expense | First minus second |
| Receivable / payable | Company A's receivable | Company B's payable | First minus second |

A line's counterpart company is the company whose balance the line eliminates, the member the preparer names. So **Company 001 income** is income of Company 001 that the line removes.

Rows are read entry by entry, from prepared and posted entries; discarded ones are left out. A check is made only when the template has at least one line of each of its two roles, so a template with income but no expense line shows no income / expense row. Each side adds up its role over every company that carries it. When each side names one company, the row is that company pair (or one company against itself). When a side names several, the entry gets one group row, such as **Company 001 + 2 more**, with company id `0`: it compares the two totals and says nothing about who traded with whom. A side with no line in the entry reads **No company**, also id `0`. Rows with the same template, companies and check are added up across entries.

An elimination line is contra to its account's natural side, so a normal elimination reads positive: a debit on an income line, a credit on an expense line, a credit on a receivable line and a debit on a payable line. The opposite side reads negative. A pair row with a zero difference is shown as agreeing; any other is a difference to resolve before posting. Each row links to **Prepare** on the group's eliminations page, for that template and the first month of the run.

Counterpart companies come only from the counterpart stored on each elimination line. A line whose counterpart company is not readable is listed in an **Unassigned lines** bucket, never guessed from the entry's description. Because every elimination line must name a counterpart, the bucket is normally empty. Lines on accounts whose role is not one of the four pair kinds are counted in the summary.

The page narrows that run with the shared period filter (`bilibi_datetime::PeriodFilter`, `apps/base/datetime/README.md`). The selected days widen to whole months, from the month of the first day through the month of the last day, and the address keeps `period`, `from` and `to`. A bookmark that still names one month as `period=YYYY-MM` reads that month. With no dates, the filter starts on the last 30 days, widened to the months those days touch. The same address is the CSV download. The read API is `finance.consolidation.intercompany.check`: `group_id` plus `from` and `to` (`YYYY-MM`), or a single `period` when the check is one month. It returns `{check}` with `from`, `to`, `period` (the first month), `period_text`, `pairs`, `unassigned`, the matched and difference counts and the other-lines total.

## Pages

`/finance/consolidation` (menu Finance, Bookkeeping) is one page for the tenant's groups. It needs `finance.consolidation.view`; the controls that change anything need `finance.consolidation.manage`. Each group is a card with its members as read-first facts: method, share and adjustment flag are edited in place, while **Add member** and **New group** open one dialog each and removal asks for confirmation. With no group yet it shows an empty state with the way to create one.

`/finance/consolidation/{group}/eliminations` is the group's elimination page, reached from its card. It shows the adjustment book, the templates and the entries. The entries use the same shared period filter as the intercompany check, widened to whole months, beside the counterpart company. A link that names one month as `period=YYYY-MM` (Prepare from the intercompany check) opens that month. Opening the book, editing a template, preparing an entry, repeating a month and confirming a post, discard or reversal each open one dialog; the month of one entry stays a single month field. With no book it says how to open one, and with no entry it says what to do next. [The intercompany check](#the-intercompany-check) has its own page. None of these pages needs a current company.

## Public API

`Consolidation` is the registry service `finance/consolidation.consolidation`. Every call takes the sealed `Scope` and authorizes its capability when it runs.

| Function | Does |
| --- | --- |
| `list_groups(db, scope, include_companies)` | Every group of the tenant with its members, plus the companies a member may choose when asked. |
| `get_group(db, scope, group_id)` | One group and its members. |
| `create_group(db, scope, &NewGroup)` | Records a group. |
| `add_member(db, scope, &NewMember)` | Adds a company with its method, share and adjustment flag. |
| `change_member(db, scope, member_id, &MemberChange)` | Changes only the fields given. |
| `remove_member(db, scope, member_id)` | Removes a member and answers what was removed. |
| `book(db, scope, group_id)` | The adjustment book with its templates and members. |
| `open_book(db, scope, &NewBook)` | Opens the adjustment book and prefills the nine templates. |
| `change_template(db, scope, &TemplateChange)` | Changes a template's name, switches and account pairs. |
| `prepare_entry(db, scope, &NewEntry)` | Prepares one template's entry for a month, filling or taking each line's amount. |
| `repeat_month(db, scope, group_id, period)` | Copies the latest earlier month's entries into `period`, skipping templates that already have one. |
| `post_entry(db, scope, entry_id)` | Posts a prepared entry as a second person. |
| `reverse_entry(db, scope, entry_id)` | Prepares the reversing entry of a posted one. |
| `reject_entry(db, scope, entry_id, reason)` | Discards a prepared entry with a reason, freeing its month. |
| `list_entries(db, scope, &EntryFilter)` | Entries by group, month range, counterpart company and status, with lines and totals. |
| `intercompany_check(db, scope, group_id, from, to)` | The [intercompany check](#the-intercompany-check) from the month of `from` through the month of `to`. |

The shared contracts are `finance.consolidation.group.list`, `.get` and `.create`, `finance.consolidation.member.add`, `.update` and `.remove`, `finance.consolidation.elimination.book.get` and `.open`, `finance.consolidation.template.update`, and `finance.consolidation.elimination.prepare`, `.repeat`, `.post`, `.reverse`, `.reject` and `.list`, and `finance.consolidation.intercompany.check`. Every operation serves every door. A write is a `SafeWrite` that previews its facts, and the write handler sets `requires_work_company` false because the record belongs to the tenant, not a workplace.

## Authorization and the write boundary

`finance.consolidation.view` reads; `finance.consolidation.manage` writes the group, the book and the templates, and prepares or repeats entries; `finance.consolidation.approve` posts, discards and reverses an entry. All three are tenant capabilities, granted to Finance and Tenant Owner. No company lock applies because no company owns the record. A write opens an audited `MutationBoundary` transaction with the scope's mutation context, asks the capability again inside it, and locks the group, member, book, template or entry row it changes. The member company is checked against the tenant in that same transaction, and an entry line's counterpart must be a member of the entry's group.

## Proof

`fixtures/walkthrough`'s `consolidation` binary sets up a sample group on the walkthrough fixture companies: nine full members, one adjustment company and one equity-accounted associate. It then opens the adjustment book with nine templates, prepares and repeats a month, refuses a duplicate month, refuses a preparer posting their own entry, has a second person post it and prepare its reversal, posts the reversal as another person, repeats a template line on several lines with a changed side, adds and removes template lines, discards a prepared entry and prepares its month again, and reads entries back by month and counterpart through the contracts and the mounted page. It also runs the intercompany check over a matched pair, a differing pair, a multi-company group row and a template with a one-sided check, then reads the check's page and CSV. It also opens a book with figures in each member company and proves the group's consolidated profit and loss and balance sheet: the group total is the members' sum, the associate is not added, a fiscal layout compares the group with its prior year, a member column equals that member's entries, and the Consolidated page renders. The group part acts as a first-time Finance person with a role and no company desk; the report part reads as a company viewer with a desk in each member. In the mounted Platform:

```sh
DATABASE_URL=postgres://…/disposable cargo run -p bilibi-finance-walkthrough-fixture --bin consolidation
```
