# ADR-0032 · Agent identity, portable messages and application decisions

Proposed 2026-12-25. Extends [ADR-0031](0031-scout-source-watch.md).

## Problem

A role name cannot distinguish two live copies of the same template. A session
can survive process restarts. An application may need a team of agents but
should never choose its own grants or edit a daemon ledger. Embedding every
new research rule in the scheduler also makes it hard to evaluate an unrelated
application against the same boundary.

## Decision

1. Share ACP v1 in `nuo-protocol`. Each live Agent owns a fresh instance UUID.
   Lookup by instance is limited to a registry that already owns that child.
   Stable session links, group membership, signing keys, authorization and
   routing stay at the host. Spawn is an optional host capability. The host
   intersects its grants with the effective role and tool selection.
2. Publish the application contract in `nuo-app-sdk` alongside the other SDKs
   in nuo-lib. Any compiler targeting import-free WebAssembly can implement
   the ABI. The app sees JSON and chooses one action. A fresh guest has no
   filesystem, network, clock, credentials or background execution. Host
   decisions use a bounded worker slot and a persistent schedule.
3. Keep package admission in nuo-plugin-host. The owner installs immutable
   bytes and explicitly pins a revision in each schedule. Installation alone
   has no effect on running roles. Use a local owner command for app lifecycle.
   Exposing another remotely manageable Wire plugin kind would require a
   separate authorization and compatibility decision.
4. Keep the schedule claim, pending reservation, cumulative usage and opaque
   state in one CAS ledger. Persist a reservation before dispatch. Recover an
   interrupted attempt without replay. A pending model task makes spend
   uncertain. An interrupted direct check invalidates the comparison without
   charging model usage. Check live authority again at admission. Uninstall
   blocks subsequent admissions and settlement but cannot undo dispatched work.
5. Keep discovery, quoted evidence, source judgments, aging, disagreement and
   reporting in the Scout package. The Review package demonstrates the same
   contract with no Web dependency. Applications cannot create peer links,
   approve proposals or write to other schedules.

## Alternatives and consequences

A separate plugin service would require its own identity, cancellation,
registration and recovery protocol. Native dynamic libraries would share the
daemon's address space. A configurable graph of workflow nodes would duplicate
control flow already available in guest code. Fresh WASM instances cost startup
time and require bounded serialization but leave one authority and recovery
path. The v1 action stream is sequential. Existing parallel team waves,
governance, cross-patrol sharing, strategy, feedback and alert delivery continue
through the existing team path. New applications require no changes to it.

Keep existing ledgers readable. Never reinterpret an approval, receipt or
budget from a team as belonging to an app. Fixed-watch owners can generate
a paused draft under a new ID. Retiring team support would require equivalent
owner controls, import and rollback tests for every historical record shape.
The new path deliberately makes no such conversion.

## Verification

Run the [application tests](../how-to/apps.md) and the ACP codec tests in
nuo-lib. Check the spawn tests in nuo-agent for handle lifetime and typed
reader observation. The [field trial](../dev/internals/scout-app-trial-2026-12-25.md)
separates real model evidence from deterministic host tests.
