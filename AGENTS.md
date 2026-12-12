# TideFS Agent Contract

TideFS plans work in [the product backlog](docs/PRODUCT_BACKLOG.md) and
integrates tested commits directly on `master`. Do not create GitHub issues
or pull requests for TideFS work. The `README.md` Product Contract is the sole
product-shape authority; claim support only from real product carriers.

## At Every Design Step: Is This Good Enough?

Run this thought experiment whenever you make a TideFS design choice, not just
at the end. Take the choice through normal operation, saturation, failure and
recovery. Ask what breaks first and whether a simpler choice does better.

1. **Can this reliably outdo OpenZFS and Ceph?** Where does the advantage come
   from at equal guarantees? Count the work done on the fast path and the work
   deferred to background processing or recovery. A weaker guarantee is not
   an advantage.
2. **Will it run well on cheap hardware?** Imagine limited RAM, cores, disk
   bandwidth and network capacity, with no RDMA or FPGA. What runs out first?
   Can the software path still do useful work and recover safely?
3. **Will it satisfy supercomputer needs too?** Imagine many clients streaming,
   hitting the same metadata, checkpointing at once, or rebuilding under load.
   What serializes? What grows with every node or request? What can run in
   parallel without weakening the guarantee?

Use the answers to improve the design now. Be explicit about assumptions and
tradeoffs that change the choice. This is a way to think, not a checklist, an
evidence requirement, or a reason to postpone judgment until benchmarks exist.
Implementation and release validation remain separate.

If the ordinary path repeatedly misses the product target, stop tuning
isolated stages. Follow the [architecture-first workflow](CONTRIBUTING.md#architecture-first-work)
before selecting another implementation slice.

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

- Before implementation, fetch `origin/master` and check the product backlog
  for work marked **Taken**. Check current code and active worktrees too. Do
  not start a parallel implementation or validation run for a taken slice;
  coordinate with its owner or choose work that does not overlap.
- Mark your slice **Taken** in the backlog before starting substantive work.
  Name the owner, the observable outcome, and the paths or carrier it covers.
  Keep the claim narrow enough for adjacent work to continue. Commit and
  push the claim to `master` before relying on it; a local note is not visible
  to other sessions. If concurrent work claims the same slice first, do not
  overwrite it.
- Commit and push each coherent, verified slice as soon as it is ready. Do
  not hold it locally for unrelated work. Update or clear the backlog claim
  when the scope changes, the work lands, or you release it. Record what
  landed and what remains; do not mark unfinished behavior complete.
- Work on a dedicated branch and worktree off current `origin/master`, not the
  shared master checkout. Respect the host's configured push safeguards.

## Ordinary Completion

When replacing an unreleased path, switch every active caller to the
replacement and remove the superseded path in the same change. Preserve
distinct current product modes and named external contracts. See the
[Unreleased Authority Policy](docs/UNRELEASED_AUTHORITY_POLICY.md#core-rule).

Apply the [formal-model requirement for new commits](CONTRIBUTING.md#formal-models-for-new-commits)
before implementing or integrating a behavior change.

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
Use the [TideFS push guard](CONTRIBUTING.md#push-guard) for every push, including
bare relays. Set and verify the approved human Git author and committer before
committing. Do not invent a session identity or bypass the hook.
Verify that upstream contains the landed commits. Keep known unfinished product
work in the repository; local commits alone aren't delivered.

## Automation Boundary

`tidefs-codex-nexus` and parked legacy automation remain stopped unless the
operator authorizes a restart. No issue or PR state selects TideFS work.
