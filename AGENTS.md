# TideFS Agent Contract

TideFS plans work in [the product backlog](docs/PRODUCT_BACKLOG.md) and
integrates tested commits directly on `master`. Do not create GitHub issues
or pull requests for TideFS work. The `README.md` Product Contract is the sole
product-shape authority; claim support only from real product carriers.

## Read Before Changing The Repository

The complete baseline for ordinary work is:

1. `README.md` — product contract and current development direction;
2. `AGENTS.md` — repository development rules; and
3. `CONTRIBUTING.md` — contribution path and ordinary definition of done.

Load specialized references from `CONTRIBUTING.md` only when the touched
surface requires them. Managed hosts may add local process and safety
constraints for their workers; those constraints do not expand the repository
baseline or public product policy.

## Ownership And Workspaces

- Pick an observable operator outcome from the backlog and inspect current
  code and active worktrees before editing overlapping paths.
- Work on a dedicated branch and worktree off current `origin/master`, not the
  shared master checkout. Respect the host's configured push safeguards.

## Ordinary Completion

An ordinary product change is complete when it:

1. delivers one named observable carrier or failure behavior;
2. changes the actual carrier path, not only a model, type, parser, fixture, or
   harness;
3. passes the smallest meaningful outer-boundary test for that behavior;
4. passes focused touched-package build and static checks plus
   `git diff --check`; and
5. gives a short residual product-risk statement.

Do not add agent-only requirements for claim IDs, evidence classes, committed
manifests or receipts, generated-register refreshes, publication verdicts,
unrelated broad suites, repeated gate scans, or blocker restatements.

A validation-only change is admissible only when it reproduces a current
product defect, creates the acceptance test for an active product slice,
repairs a test that hides a real failure, or removes low-signal validation
machinery. It must name the product risk and current consumer; test-count
growth is not an outcome.

## Validation And Safety

- Keep build output outside the repository, normally in
  `/root/ai/tmp/tidefs-target-codexN`.
- Check disk headroom before work, before heavy validation, and after creating
  large artifacts. Compare a heavy run's measured or conservatively estimated
  peak with available space. If it cannot fit while leaving enough space to
  abort and remove this task's own output, use a focused run or ask the
  operator; do not invent a fixed host threshold or delete another task's data.
- Before implementing richer functionality, apply the performance gate in
  `CONTRIBUTING.md`. A passing but untimed xfstests run does not qualify it.
- Use the narrowest checks that cover the changed risk. Reserve broad xfstests,
  RDMA, kernel, distributed, and release-candidate runs for relevant carrier or
  milestone gates.
- Never store TideFS secrets in GitHub or this repository. Keep credentials,
  private keys, tokens, secret values, and encrypted secret payloads only in
  host-local or operator-owned storage outside both.
- Preserve the `GPL-2.0-only WITH Linux-syscall-note` model. Read
  `docs/LICENSING.md` before touching imported, vendored, generated, or
  license-boundary material.

## Review And Integration

Keep commits scoped and bisectable, with imperative subjects. Review the diff
and actual carrier checks. Reconcile concurrent changes from `origin/master`,
rerun affected checks, and push a normal non-forced fast-forward to `master`.
Verify that upstream contains the landed commits. Keep known unfinished product
work in the repository; local commits alone aren't delivered.

## Automation Boundary

`tidefs-codex-nexus` and parked legacy automation remain stopped unless the
operator authorizes a restart. No issue or PR state selects TideFS work.
