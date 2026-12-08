# Unreleased Authority Policy

Maturity: current policy guardrail.

This document is a current policy guardrail. It does not authorize a release.
The README Product Contract defines TideFS's product shape and current support
boundary; an explicit operator-owned publication decision is required for any
release. TideFS has not had a public release. Internal formats, fixtures, daemons,
transport paths, and design sketches in this repository are pre-release work
unless a current policy document or the product backlog names an external ABI,
protocol, or operator-owned data set that must be preserved.

## Core Rule

Choose one current authority for each unreleased behavior. When replacing an
implementation, switch every active producer, consumer, and operator entrypoint
to the replacement and remove the superseded path in the same change. Update
tests, fixtures, help, and documentation with the code. Remove aliases,
selectors, fallbacks, and duplicate authority that exist only to preserve the
old path. A cutover is not complete while an active caller still uses it.

Preserve distinct current product modes and shared code they still use. Keep
superseded designs in Git history, not in the active runtime. A historical
fixture may remain to test an explicit refusal or a named external boundary;
it does not justify a runtime fallback.

For TideFS-owned storage, change the existing encoding in place. Do not bump
an on-disk version number, introduce a numbered successor layout, or put a
version bump in a magic tag instead. When layouts change, update all active
producers and consumers and regenerate development fixtures. Reject invalid
media; never infer a storage mode from a failed decode. Record actual storage
configuration (for example, whether slots can be reused or how many pack slots
exist) as configuration, not as the next format version.

This policy does not freeze transaction generations, per-object revisions, or
lease epochs. It does not redefine external formats such as ext4 or S3. A
public repository or a successful test run is not a first release.

## Allowed Compatibility

Compatibility work is allowed only when it names the real boundary being
preserved:

- Linux, POSIX, kernel, syscall, or third-party ecosystem behavior;
- a wire protocol or on-disk format that has shipped outside the pre-release
  tree, or a named operator-owned data set that must be preserved.

If one of these boundaries requires a temporary bridge, record its owner,
scope, validation, and removal criteria in the product backlog. A backlog item
alone does not justify a bridge for unreleased code or disposable data.

## Naming

Avoid naming active pre-release code paths "legacy" or presenting them as
product compatibility surfaces. Prefer names that state what the path actually
does, such as:

- current authority;
- retired pre-release path;
- historical input;
- receiptless path;
- non-pool store;
- external compatibility boundary.

Use "legacy" only when referring to an actual external contract or a historical
artifact that is not part of current product design.

## Review Checklist

Before adding compatibility, migration, downgrade, or fallback behavior, verify
that the backlog entry answers all of these:

1. What released external boundary or operator-owned data requires this path?
2. What current authority would be simpler if no released boundary existed?
3. How is the compatibility path validated through the real boundary?
4. What condition removes, retires, or graduates the path?
5. How does the wording avoid claiming that pre-release leftovers are product
   compatibility promises?
