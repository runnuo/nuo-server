---
id: ADR-0055
title: "Live thread skills and MCP controls"
status: draft
date: 2026-12-29
scope: [nuo-server, nuo-agent, nuo-protocol]
superseded_by: null
---

# 0055. Live thread skills and MCP controls

Proposed on 2026-12-29. Implemented locally, pending maintainer review.

## Context

A skill can be discoverable, blocked, available only to a tool, or eligible for
a prompt mention. An MCP connector can have fewer visible tools than the upstream
service reports. Both answers depend on the selected thread. A completion list
omits blocked skills and a configuration file cannot establish runtime readiness.

## Decision

The session assembler supplies one skill registry to the agent, completion
engine and built-in tools. The agent projects effective policy into the existing
thread context. A session denial survives rediscovery by exact skill name.
A toggle can lift only that session's denial. Host policy and quarantine still
apply. Previously delivered messages and tool responses remain in history.

The driver handles context reads, revocations and capability changes through
one path. After a change it sends the current snapshot, including when the
request failed. The MCP runtime publishes the tool set and server statuses
together. Join each installed tool by its publisher and canonical name. A
server name cannot be reconstructed reliably from a sanitized tool name.
Expose only timeout, trust review or generic failure in status fields. Keep
connector diagnostics out of the display contract. Existing MCP trust checks
still govern every connection, including reconnects.

Wire 53 adds skill policy fields, a session toggle and a private preview.
The toggle requires local owner IPC. A preview resolves an exact registry
name on an existing subscription. The connection obtains the live agent
from that attachment, checks admission at load time and sends the body only
to the requesting connection through a correlated control reply. Content
does not enter the shared thread event stream, the transcript or a model
request. Limit source documents to 1 MiB and previews to the first 16 KiB
on a UTF-8 boundary. Larger resources belong in accompanying files.

## Alternatives and consequences

- Extending the completion list with disabled entries would advertise
  unusable mentions. Keep discovery and eligible suggestions separate.
- Broadcasting full skill bodies would expose instructions to other subscribers
  and repeat file reads on each refresh. A private on-demand read costs one
  extra round trip and requires an active subscription.
- Editing global configuration or trust from a session switch would affect
  other sessions and could start an unreviewed command. Leave durable settings
  and trust review with their existing owners.
- A second catalog service would duplicate role filtering and impose another
  synchronization boundary. Reuse the existing context snapshot. Refresh
  samples the current registry and connection state. It never starts a rescan
  or a connection. Changes made outside the session can require another refresh.

Wire versions must match. Update Server, CLI, Desktop and third-party clients
together. There is no database migration for this change.

## Verification

The registry tests cover rescans, concurrent denial during loading, model
visibility and preview limits. Server tests cover changed files, project
trust, mention eligibility and MCP publication. The isolated MCP test uses
two threads and a real stdio connector. The Desktop Wire fixture checks
private previews, session toggles, completion and WebSocket denial.
