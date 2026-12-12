# Contributing to TideFS

TideFS is pre-alpha filesystem and storage work. Keep contributions bounded,
reviewable, and honest about behavior observed through real product carriers.

## Read Before Changing The Repository

The complete baseline for ordinary work is:

1. `README.md` — product contract and current development direction;
2. `AGENTS.md` — repository development rules; and
3. `CONTRIBUTING.md` — this contribution path.

Load specialized references only when the touched surface needs them:

- tests: `docs/TEST_SIGNAL_POLICY.md`;
- CI, workflows, runners, or secrets: `docs/GITHUB_CI.md`;
- licensing, provenance, or imported code: `docs/LICENSING.md`;
- durable review debt: `docs/REVIEW_TODO_POLICY.md` and
  `docs/REVIEW_TODO_REGISTER.md`;
- unreleased compatibility or migration behavior:
  `docs/UNRELEASED_AUTHORITY_POLICY.md`; and
- control formats or JSON: `docs/CONTROL_FORMAT_AND_JSON_POLICY.md`.

Use relevant architecture or operator references only when the change
touches that subsystem. A document's existence does not make it required
reading or current product authority.

## Architecture-first work

A structural failure or a change to an authority boundary starts with design.
Use the existing owning design document and backlog. Keep the workflow
proportionate: no new tracker or approval ritual.

1. **Set the whole outcome.** Name the product operation, the state users
   depend on, the failure and recovery guarantee, and the equivalent
   reference. Trace the real path at a pinned revision. Separate observed
   limits, hypotheses, and product gaps.
2. **Choose the mechanism.** Compare keeping the current design with changing
   its unit of work or authority. Explain ownership, progress, the resource
   bound, recovery, migration and the cost moved elsewhere. On cheap
   hardware and at scale, name what saturates first. Record the choice,
   rejected alternatives and unresolved risks in the owning design.
3. **Define a result that can reject the design.** Before implementation,
   state the real carrier, correctness and performance comparators, negative
   cases and the result that sends the team back to design. Do not use a
   component pass, callback count or local speedup to stand in for the user
   outcome. Start with the smallest complete transaction or user-visible
   path, not a demonstration that deliberately omits its hardest dependency.
4. **Build, verify and decide.** Keep formal properties, real mounted or
   deployed evidence, and measured guarantees distinct. Ship coherent
   verified slices through the ordinary path. If the architecture fails
   its gate or repeated local wins do not change the limiting path, stop
   optimizing that path and revisit the mechanism. Keep the backlog honest
   about what shipped and which claim remains unqualified.

See the [foreground storage redesign](docs/design/foreground-storage-redesign.md#succession-design-and-acceptance)
for this workflow applied to local and clustered storage.

## Development Environment

Prefer the repository CI shell and keep Cargo output outside the repository:

```sh
export CARGO_TARGET_DIR=/tmp/tidefs-target
nix develop .#ci
```

Use `nix develop` when the selected runtime check needs the broader tools from
the default shell. A manual environment must match `rust-toolchain.toml` and
provide the native dependencies required by the focused check. Keep `.envrc`,
local configuration, build output, and runtime artifacts out of commits unless
they are intentional, reviewed repository inputs.

## Formal models for new commits

Every new commit that changes TideFS behavior must be covered by a formal
model. Before implementing the change, identify the observable transition,
its failure cases, and the invariant that must hold. Start with the owning
model under [`proofs/`](proofs/). If the transition, failure, or assumption
is missing, extend that model, or add one if none applies. Machine-check the
affected properties before the implementation lands. A model and its code may
land together or the model may land first; do not defer the proof to later work.

Name the model and property in the commit message and say how the changed
code conforms. If an existing theorem suffices, cite and recheck it rather
than adding a redundant lemma. Exercise the corresponding behavior through
the actual carrier, including the refusal or recovery path when relevant.
Distinguish what the checker proved, what the test observed, and what remains
assumed about the allocator, media, kernel or peers. A passing test is not a
proof, and a proof about a model does not establish that the code implements it.

For commits that do not change behavior (for example, fixing a typo), no new
model is needed. A refactor that claims to preserve behavior must identify the
existing invariant and check that its assumptions still hold.

## Ordinary Definition Of Done

When replacing an unreleased implementation, switch its active callers, tests,
and documentation to the replacement and remove the old path in the same
change. See the [full cutover rule](docs/UNRELEASED_AUTHORITY_POLICY.md#core-rule).

Before starting a feature that adds functionality, name the existing product
path it depends on and show that it meets the [performance acceptance gate](docs/TEST_SIGNAL_POLICY.md#performance-acceptance).
If it does not, scope the work to the bottleneck, correctness fix, or missing
comparison instead. Re-run the affected comparisons on the proposed change.

In addition to formal-model coverage, an ordinary TideFS product change is
complete when all five conditions hold:

1. It delivers one named observable carrier or failure behavior.
2. It changes the actual carrier path, not only a model, type, parser, fixture,
   or harness.
3. The smallest meaningful outer-boundary test passes. For feature work, the
   representative workload and any applicable timed xfstests comparisons also pass.
4. Focused touched-package build and static checks plus `git diff --check`
   pass.
5. State any remaining product risk.

Ordinary work does not require:

- a claim ID or evidence class;
- a committed evidence manifest or runtime receipt;
- a generated claim, documentation, or authority register refresh;
- a release-readiness or publication verdict;
- an unrelated whole-workspace, kernel, RDMA, xfstests, distributed, or
  release-candidate suite;
- comments that restate unchanged blockers.

Additional publication or assurance work belongs only to an actual tag,
release candidate, externally consumed compatibility or support statement, or
the security or legal boundary that requires it.

Choose the narrowest commands that prove the acceptance checks. Substitute the
actual package and test filter in focused commands such as:

```sh
cargo check -p PACKAGE --locked
cargo test -p PACKAGE --locked TEST_FILTER
cargo fmt --check
git diff --check
```

Documentation-only changes normally need `git diff --check` and resolution of
every edited link and path. A cleanup change must name the waste removed and
preserve the nearest carrier behavior; deletion volume alone is not proof.

A validation-only change is admissible only when it reproduces a current
product defect, creates the acceptance test for an active product slice,
repairs a test that hides a real failure, or removes low-signal validation
machinery. It must name the product risk and current consumer; test-count
growth is not an outcome.

## Work and integration

Select work from the [product backlog](docs/PRODUCT_BACKLOG.md). Keep TODOs in
repository docs, not GitHub issues or pull requests. Start with one observable
result, the changed carrier, and the focused checks that prove it. Do not copy
that into a second tracking system.

Use scoped, bisectable commits with imperative subjects. Update from
`origin/master`, retain concurrent changes, run the affected checks, then push
directly to `master` with a normal non-forced fast-forward. Verify remote
ancestry. Do not bypass configured host or repository safeguards.

### Push guard

Install the TideFS pre-push hook before **any** TideFS push. This applies to
worktrees, automation, and bare publishing relays. Do not use `--no-verify`
or a client that skips Git hooks. This is a local check, not a GitHub rule;
cloning the repository does not install it.

From the root of a fresh TideFS checkout with Python 3 available, run:

```sh
git config --local core.hooksPath .githooks
git config --show-origin --get core.hooksPath
```

If a clone already runs a hook, have the existing hook invoke the TideFS
check with Git's original two arguments and input. Do not disable other
checks. On a bare relay, install the same executable from a verified
TideFS revision into the relay's hook directory, and check its configured
path before publishing.

Use the operator-approved human Git name and email for both the author and
the committer. To use the established TideFS maintainer identity when
authorized to do so:

```sh
git config --local user.name 'Pavel Snajdr'
git config --local user.email 'snajpa@snajpa.net'
git var GIT_AUTHOR_IDENT
git var GIT_COMMITTER_IDENT
```

The guard checks both fields, without `.mailmap` substitutions, for every
commit the push adds to the destination ref. A new ref is checked against
the destination's advertised `master`. If an identity is wrong, correct the
unpublished commits and push again. If a distinct identity is legitimate,
the maintainer must approve and update the guard before it can be used.
Do not add an exception to make an already-created commit pass. Fetch enough
history to verify the outgoing range. The guard refuses non-fast-forward
updates to `master`.

## December 11, 2026 master history repair

The operator approved a one-time identity repair. It replaced `dedb9b26` with
`1a8b6cbf` on `master` without changing the file tree. If your clone still
uses the old ancestry, fetch the repaired branch and rebase **only** your
unpublished commits onto it. Do not merge the old `master` back in or force
push it. Preserve a local backup before moving an existing branch. Earlier
QA records retain the original commit IDs identifying the builds tested.

## Secrets

GitHub and this public repository are not TideFS secret stores. Do not commit
credentials, private keys, tokens, secret values, or encrypted secret payloads,
and do not configure them as GitHub repository, organization, or environment
secrets. Keep TideFS secrets only in host-local or operator-owned storage
outside GitHub and outside this repository.

## Licensing And Provenance

TideFS uses `GPL-2.0-only WITH Linux-syscall-note`. Preserve workspace package
metadata, first-line Rust SPDX headers, Linux-kernel-specific notices, and the
provenance and licenses of vendored or imported code. Do not rewrite third-party
notices to the TideFS license. Read `docs/LICENSING.md` before adding or
modifying imported, vendored, generated, or license-boundary material.
