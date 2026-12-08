# Consolidation

Keep the groups of companies that Finance reports as one, and each member company's ownership share, consolidation method and effective date.

## Start here

Open **Consolidation** under Bookkeeping. Create a group with a name and the parent label its reporting tree starts from, then add the member companies. A group is the tenant's record, so every company of the tenant can be a member, and a person with a role but no company desk can still keep it.

## Keep in mind

This slice records the group only. It posts nothing and reads no company's ledger figures. Elimination entries, the intercompany check and the consolidated profit and loss and balance sheet are later slices; they read a group through `finance.consolidation.group.get`.

Module ID: `finance/consolidation`, crate `bilibi-finance-consolidation`. The module owns `finance_consolidation_groups` and `finance_consolidation_members`, declared by the migration `finance-consolidation-001-groups`. A group has a name (unique in the tenant), a parent label, and members. A member names a company of the same tenant, one consolidation method, an ownership share and an effective-from date. At most one member of a group is flagged as its adjustment company, the member that will hold eliminations and group adjustments.

## The group model

| Part | Meaning |
| --- | --- |
| Group | The reporting unit: `name` is the group's own name, `parent_label` is the top of its reporting tree (for example `SBG CONSO`). |
| Member | A company of the tenant consolidated into the group. |
| Method | `full` adds the company's figures at its share; `equity` brings an associate in through share of results. |
| Share | A percentage above 0 and at most 100, stored to four decimal places. A wholly owned company is 100. |
| Effective from | The date the company joins the group. Later slices use it to decide membership for a period. |
| Adjustment company | One member at most, flagged as the company that holds eliminations and group adjustments. It is an ordinary member with its own share and method. |

All member companies must belong to the group's tenant; the database enforces it with a foreign key to `companies (tenant_id, id)`, and one company appears once in a group. Removing a member deletes its row; the audit trail keeps the change.

## Pages

`/finance/consolidation` (menu Finance, Bookkeeping) is one page for the tenant's groups. It needs `finance.consolidation.view`; the controls that change anything need `finance.consolidation.manage`. Each group is a card with its members as read-first facts: method, share, effective date and adjustment flag are edited in place, while **Add member** and **New group** open one dialog each and removal asks for confirmation. With no group yet it shows an empty state with the way to create one. The page needs no current company.

## Public API

`Consolidation` is the registry service `finance/consolidation.consolidation`. Every call takes the sealed `Scope` and authorizes its capability when it runs.

| Function | Does |
| --- | --- |
| `list_groups(db, scope, include_companies)` | Every group of the tenant with its members, plus the companies a member may choose when asked. |
| `get_group(db, scope, group_id)` | One group and its members. |
| `create_group(db, scope, &NewGroup)` | Records a group. |
| `add_member(db, scope, &NewMember)` | Adds a company with its method, share, effective date and adjustment flag. |
| `change_member(db, scope, member_id, &MemberChange)` | Changes only the fields given. |
| `remove_member(db, scope, member_id)` | Removes a member and answers what was removed. |

The shared contracts are `finance.consolidation.group.list`, `.get` and `.create`, and `finance.consolidation.member.add`, `.update` and `.remove`. Every operation serves every door. A write is a `SafeWrite` that previews its facts, and the write handler sets `requires_work_company` false because the record belongs to the tenant, not a workplace.

## Authorization and the write boundary

`finance.consolidation.view` reads; `finance.consolidation.manage` writes. Both are tenant capabilities, granted to Staff and Tenant Owner. No company lock applies because no company owns the record. A write opens an audited `MutationBoundary` transaction with the scope's mutation context, asks the capability again inside it, and locks the group or member row it changes. The member company is checked against the tenant in that same transaction.

## Proof

`fixtures/walkthrough`'s `consolidation` binary sets up the SBG-shaped group on the walkthrough fixture companies: nine full members, one adjustment company and one equity-accounted associate, then reads it back through the operation contracts. It acts as a first-time Finance person with a role and no company desk. In the mounted Platform:

```sh
DATABASE_URL=postgres://…/disposable cargo run -p bilibi-finance-walkthrough-fixture --bin consolidation
```

## What later slices add

- Elimination entries: an adjustment book whose lines carry the counterpart company, templates for the elimination categories, a monthly repeat and an approval step.
- The intercompany check: group income and expense, and receivable and payable, by company pair with their differences, before an elimination posts.
- Consolidated reports: the existing statement sections over the group sum, with one column per member, the adjustment column and the group total, and drill-down to a member's entries.
