# ADR 0006: Delivery and test policy

Status: accepted (owner, 2026-12-13)

## Decision

1. Work is planned in small milestones ordered by importance. One milestone is worked on at a time.
2. While developing, only targeted tests run locally: the tests of the function that was just written.
3. The complete test suite runs in CI.
4. Only a finished milestone is pushed: one branch, one pull request per milestone. CI is triggered only by
   that pull request (and by manual dispatch), never by a plain push.
5. A red CI run is read completely, all failures are fixed locally, then one push follows. When CI is green
   the pull request is merged, the milestone is closed and the next one starts.

Details: [09-testing-and-workflow.md](../concept/09-testing-and-workflow.md).

## Consequences

- Few CI runs, each meaningful; the workstation stays free of long test runs.
- Integration problems appear at the end of a milestone, so milestones must stay small (at most about ten
  issues) and every issue needs good targeted tests.
- Unpushed work exists only locally until the milestone is done. The owner decided that no separate backup
  is made: milestones are small and the workstation's normal backup applies.
