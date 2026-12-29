# ADR-0047 Proactive discovery, bounded search-then-read receipts, and online nomination review

Accepted 2026-12-25

## Context

Stages 10–11.5 delivered host-attested structured reports, `owner_only`
visibility, two-tier retention, and permission-filtered exports for fixed-source
monitoring workflows. Proactive research workflows such as Scout require four
additional guarantees before running unsupervised against open web discovery:

1. **Least-privilege capability separation**: Default fixed-source monitoring
   must never inherit web-search capability (`search_web`). Open-web search
   must require explicit activation and server-wide spawn grants for a separate
   search-authorized agent member.
2. **Verifiable search-then-read receipts**: A search-authorized discovery task
   needs to run a bounded search before reading one candidate page without
   weakening host receipt attestation or allowing unbounded search loops.
3. **Online nomination review without authority drift**: Unapproved discovered
   URLs must remain `owner_only` and never gain subsequent `pages` or direct
   check access. Owners must be able to reject nominations or promote approved
   nominations into fixed polling through the existing two-phase
   `ManageWorkflow` confirmation flow (`nuo action --manage` and Desktop
   Manage) — without adding new top-level CLI flags, new `ControlRequest`
   verbs, or host-side plugin coupling.
4. **Spend and repeat-proposal suppression**: When repeated discovery or fixed
   cycles produce no new facts or novel candidate URLs, workflows must suppress
   redundant proposals, duplicate nominations, redundant synthesis turns, and
   runaway discovery spend.

## Decision

### 1. Bounded search-then-read `PageCapture` in `nuo-agent`

- Extend `PageCapture` (`nuo-agent/src/interop/spawn/run/scheduled.rs`) solely
  for children whose canonical tool snapshot includes `search_web` under
  `Watch::SingleRead` (never `Watch::Exact`):
  - Default `read_url`-only roles (`has_search == false`) retain exact
    single-`read_url` semantics; any other tool call yields `InvalidSequence`.
  - Explicitly search-authorized roles (`has_search == true`) may execute **at
    most one** canonical `search_web` call returning `ToolOutput::WebSearch`
    before **at most one** canonical `read_url` call returning a complete
    `ToolOutput::WebArticle`.
  - A second `search_web`, any call after `read_url`, or any other tool
    disqualifies the survey (`InvalidSequence`).
- Every confirmed discovery receipt still carries host-attested
  `(url, digest, quoted_fields)` so nominations remain backed by verbatim page
  evidence rather than unverified search snippets.

### 2. Generic `Input::List` for owner-edited denylists and lists

- Add `Input::List { label, max_items, max_bytes }` (bounded to 1–32 items,
  1–4096 bytes each) to `nuo_protocol::plugin::inputs::Input`.
- Expose indexed fields `<key>.count` and `<key>.1..=<n>`, mirroring
  `Input::Records`, so CLI (`--manage PLAN edit --set ...`) and Desktop
  (`workflow_inputs`) edit bounded string lists automatically with zero
  plugin-specific UI or Wire extensions.

### 3. Opt-in discovery member & workflow separation in Scout

- Keep `agents/scout` strictly `read_url`-only and `workflows/scout` bound only
  to `["scout", "reviewer"]`.
- Publish `agents/discoverer` (`tools = ["search_web", "read_url"]`) and
  `workflows/scout-discover` (`agents = ["scout", "discoverer", "reviewer"]`,
  `discover = true`, `allow_search = true`) as opt-in members in the Scout
  extension package using the same compiled `app.wasm` artifact.
- Unapproved URLs returned during discovery are persisted only as `owner_only`
  diagnostics/evidence and bounded `state.candidates` entries. They never enter
  `state.pages` or `plan.app.pages` and are stripped from remote
  `Operation::Report` views and public exports.
- Owner-confirmed `ManageWorkflow(Edit)` changes to `sources`, `discover`,
  `rejected`, `proposals`, or `max_deferrals` are accepted on an existing
  checkpoint (while changing `objective` still requires a fresh schedule):
  promoting an approved URL into `sources` rebuilds `plan.app.pages` via
  `inputs::configure`, invalidates stale deferral digests and pending
  proposals, and preserves verified fact history and lifetime spend. Turning
  `discover = false` reverts survey dispatch to read-only `scout`.

### 4. No-new-facts repeat-proposal and spend suppression

- **Duplicate & rejected nominations**: URLs in `policy.rejected` emit
  `owner_rejected` (never `owner_review_required`); already-seen `(url, digest)`
  nominations emit `duplicate_nomination` and do not reset the idle counter.
- **Discovery cooldown**: After `max_idle_discovery_cycles` (default `2`,
  bounded `0..=10`) consecutive discovery cycles with neither new facts nor
  novel candidates, Scout commits a zero-task deferred `discovery_cooldown`
  report (`owner_only` diagnostic, 0 child dispatches, 0 tokens) until the
  owner edits policy/rejections, an upstream change arrives, or existing
  evidence TTL expires.
- **Unchanged-facts synthesis & proposal suppression**: When fixed-source
  re-surveys confirm the exact prior verified facts with no changes, Scout
  reuses `state.last_summary` without invoking `reviewer` (0 synthesis tokens,
  0 repeat proposals). Across all edit kinds (`question`, `member`, `weight`,
  `retire`), rejected proposals cannot be repeated on unchanged evidence, and
  active pending proposals surface as an `owner_only` `proposal_pending`
  diagnostic.

## Verification

- `nuo-lib`: unit tests verify `Input::List` validation, bounds, defaults,
  fields, and round-trip configuration.
- `nuo-agent`: unit tests verify 1-search + 1-read success with verbatim
  `quoted_fields`, rejection of 2nd `search_web`, and rejection of
  `read_url`-then-`search_web`.
- `nuo-ext-scout`: unit tests, Python host tests, and `plugin verify`
  cases verify `scout` vs `scout-discover`, online source promotion,
  `owner_rejected` / `duplicate_nomination` / `discovery_cooldown`, unchanged
  synthesis skipping, and non-question proposal deduplication.
- `nuo-server`: hermetic E2E verifies separate activation/grants for `scout` vs
  `scout-discover`, bounded `search_web` + `read_url` nomination without
  granting `pages` authority, zero-spend `discovery_cooldown`, online `--manage`
  reject + promote into fixed polling, and reviewer-free unchanged cycles.
