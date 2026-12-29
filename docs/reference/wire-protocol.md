# Nuo Wire 54

The [Wire definitions](https://github.com/runnuo/nuo-lib/blob/main/crates/nuo-protocol/src/wire.rs) specify the envelopes. The [independent JavaScript consumer](../../tests/daemon-smoke.mjs) exercises the handshake, controls, subscriptions and concurrent requests. Run it against an isolated instance with `python3 scripts/check_wire.py` after building the server.

## Discovery and transports

Use `nuo-server --print-discovery-path` to locate the private discovery record. Validate process identity and the protocol number before dialing. Treat the record as a secret. A local Unix endpoint has this shape.

```json
{"kind":"unix_socket","address":"/run/user/1000/nuo-server/server.sock"}
```

Read the endpoint from `local_endpoint`. Native sockets and Windows named pipes carry a four-byte big-endian length followed by that many bytes of UTF-8 JSON, up to 64 MiB. Each WebSocket text message carries one JSON object. Use TLS outside loopback. Send credentials with an Authorization bearer header or the `bearer.<token>` subprotocol. Plugin inventory and mutations require owner IPC even on authenticated loopback connections.

## Handshake and control

Each connection starts with a Hello. Declare either `Interactive` or `Autonomous`. Both peers require protocol 54. The optional client product version is diagnostic metadata. Reject a mismatched protocol with `protocol_mismatch` and close the connection.

```json
{"type":"Hello","protocol":54,"posture":"Interactive","monitor":{"watch":true,"include_idle":true}}
```

Read ServerHello and its initial monitor snapshot when requested. During initialization, wait for a ServerPhaseChanged monitor event indicating ready or reloading. Treat failed and draining as terminal for admission.

```json
{"type":"Control","request_id":1,"request":{"verb":"create_thread","project":"/path/on/server"}}
```

`project` is an optional **absolute directory path on the server**. When supplied (in `create_thread` or `Subscribe`), the server validates that the path is absolute, exists, and is a directory on its own host; relative or missing paths are refused. When omitted, a fresh thread is created unbound (`workspace: None`) rather than guessing the daemon's own working directory.

Match ControlReply by request_id. Check ok before using thread_id. Controls and subscriptions share a connection-local request ID space. Correlate Error frames by request_id when present.

Use the session-free `get_server_endpoints` control to inspect a listener, including when no thread is active. Decode ControlReply.payload as a JSON string carrying tcp_port, tcp_active and an optional local_endpoint. Only owner IPC can see the local address. Reports never include credentials. The local supervisor owns server reload, shutdown and listener changes.

## Skills and MCP

[Wire 54](https://github.com/runnuo/nuo-lib/blob/main/docs/reference/wire-54.md#skills-and-mcp) describes
the request frames, skill policy flags and MCP state variants. Upgrade all
clients and the daemon together. Wire 53 handshakes receive `protocol_mismatch`.

Use `QueryThreadContext` on the active subscription for the live inventory.
The local owner can request `ToggleSkill` for this session and use the private
`preview_skill` control to fetch a bounded body. A preview never appears on
the thread broadcast. MCP changes use the existing `ToggleMcpServer`,
`ReconnectMcpServer` and `ToggleTool` requests. A reconnect respects
workspace and user asset trust. See [ADR-0055](../adr/0055-live-thread-capabilities.md).

## Managed skill directories

Wire 54 adds `manage_skill_package` over local owner IPC. A thread is optional.
The source is an absolute directory on the server. The server resolves the
destination from the selected scope. The reply payload is a JSON string.

```json
{"type":"Control","request_id":2,"request":{"verb":"manage_skill_package","request":{"action":"preview","source":"/tmp/release-review","target":{"scope":"user"}}}}
```

Preview returns a plan with the target path, complete UTF-8 `SKILL.md`,
per-file SHA-256 inventory, digest, previous digest, local-change flag and
`expected_plan`. For a catalog install compare the returned identity and digest
with the verified catalog entry. Show the plan before sending `install` with
the same source, target and `expected_plan`. A changed source or installed
version invalidates the plan. Neither request executes a script.

Use `list` with the target to retrieve managed receipts. Receipts omit
instruction bodies and approval tokens. Use `uninstall` with the target,
`name` and current `expected_digest`. Server refuses to overwrite unmanaged
or locally edited files. See [skill scopes and trust](security.md#skill-installation).

## Reviewed plugins

Use `apply_reviewed_plugin` over owner IPC to install and approve a reviewed
provider, tool or agent. Supply its `kind`, `id`, reviewed `digest`, absolute
`source`, `previous_digest` and `previous_admission`. The two previous fields
are null for a new package. Omit the source to approve the exact existing
revision. The server compares both the content and admission state before
changing either. A revoked or expired grant requires a separate decision.

## Bundle receipts

The owner-only `manage_bundle` control accepts a nested request. Use
`{"action":"list"}` to read receipts. Use `record` after successful member
installation with a `receipt` object containing the bundle `id`, semantic
`version`, `digest` and `members` map of package IDs to SHA-256 digests.
Supply `previous_digest` when replacing an existing receipt. Use `forget`
with `id` and `expected_digest` to remove only the record. Both mutations
return the affected receipt. See [ADR-0056](../adr/0056-portable-skill-installation.md).

## Controlled computer use

Each session operates on one in-memory, 72-column by 16-row form. The provider can propose edits to shared controls. It has no access to the desktop, input devices or clipboard.

Obtain the owner's consent for each session. Open a fresh local owner IPC connection and omit `monitor` in Hello. Wait for `Ready` or `Reloading`, then send `open` as the first application message. These are separate frames.

```json
{"type":"Hello","protocol":54,"posture":"Interactive"}
{"type":"Computer","request":{"action":"open","provider":"studio-computer","consent":true,"surface":{"id":"dispatch","controls":[{"id":"ready","row":3,"label":"Ready for review","state":{"kind":"checkbox","value":false}}]},"observe":["ready"],"operate":["ready"]}}
```

List at least one control in `observe`. Use a subset of those IDs in `operate`, or an empty array for read-only access. Both lists require unique IDs. The daemon resolves the model and endpoint from the [installed provider and the owner's grant](../how-to/provider-plugins.md#controlled-computer-use).

On `review`, show the owner the target, exact edit and remaining time. Send `approve` only after the owner confirms that edit. Copy only the current single-use ticket. It expires on the daemon within 30 seconds of issue.

```json
{"type":"ComputerEvent","event":{"event":"review","ticket":"82f99b4f-e676-4563-804b-aa255c664321","operation":{"kind":"click","target":"ready","x":1,"y":3},"ttl_ms":30000}}
{"type":"Computer","request":{"action":"approve","ticket":"82f99b4f-e676-4563-804b-aa255c664321"}}
```

Refresh the local form from the full `surface` in each `applied` event. Each subsequent proposal requires a fresh decision. While waiting for a proposal or reviewing it, the owner can send `takeover` or `finish` without approving anything.

```json
{"type":"Computer","request":{"action":"takeover"}}
```

The daemon drops the provider connection and pending approval before returning `taken_over` with the full form. The owner can then send `manual` edits to any control, including unshared controls. Wait for `applied` after each edit. Only `manual` and `finish` are accepted in this mode.

```json
{"type":"Computer","request":{"action":"manual","operation":{"kind":"click","target":"ready","x":1,"y":3}}}
{"type":"Computer","request":{"action":"finish"}}
```

An owner finish or provider completion returns `ended` with the final form and closes the connection. Treat `error` or disconnection as terminal. The daemon discards the form on disconnect. A new session needs fresh consent, input and permissions.

## Voice sessions

For voice, use a fresh owner IPC connection, omit the monitor field in Hello, wait for server readiness and send the open request as the first application message. The caller must obtain explicit consent before every session.

```json
{"type":"Voice","request":{"action":"open","provider":"studio-voice","consent":true,"formats":["pcm16_16000"]}}
{"type":"VoiceEvent","event":{"event":"ready","format":"pcm16_16000"}}
```

Open the recording and playback streams only after validating Ready. The nested audio and acknowledgement messages follow the [provider stream rules](../how-to/provider-plugins.md#streaming-voice). The daemon resolves the endpoint and model. Drop both devices on interruption, cancellation, error, disconnection or end. Discard late samples immediately when the user stops. The terminal events are `ended`, `interrupted`, `cancelled` and `error`. Each ends the connection. Do not reuse a prior consent or sequence number on reconnect.

## Thread multiplexing

Replace THREAD_ID with the returned ID.

```json
{"type":"Subscribe","request_id":2,"target":{"kind":"attach","id":"THREAD_ID"}}
```

Subscribed acknowledges the request and assigns a strictly increasing positive generation on this connection. A Pick response requires an explicit thread choice. Wait for ThreadSnapshot and then a ready ThreadPhase before sending work.

```json
{"type":"Request","thread_id":"THREAD_ID","request":{"CompleteComposer":{"request_id":7,"text":"/mod","cursor":4}}}
```

Every Request and Response identifies its thread with a nonblank ID. Queue and steering payloads must agree with the envelope address. Match Response by thread_id and generation, then use the inner request ID for ComposerCompletions. A ConversationCleared or ConversationReplaced event may transfer an existing generation from its previous_id to its new thread_id. Discard retired routes and unmatched generations.

```json
{"type":"Unsubscribe","thread_id":"THREAD_ID"}
```

Unsubscribe releases the subscription without deleting history. EndThread ends the addressed session. Every watcher retires that route on Exit or a failed ThreadPhase. Other subscriptions remain active. Reconnect with an empty routing table and fresh subscriptions. Never replay mutations automatically.

## Private daemon fixture

Run `python3 scripts/check_wire.py --peer COMMAND [ARGS...]` to replace the Node peer with a consumer test. The command runs in the caller’s directory with an isolated `NUO_HOME`, a discovery file at `NUO_TEST_DISCOVERY`, and `DAEMON_URL` and `DAEMON_TOKEN` for the loopback connection. Keep the token out of logs. The fixture propagates test failures and stops the daemon on exit.
