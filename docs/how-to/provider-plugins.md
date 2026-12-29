# Provider Plugins

Package any LLM surface — endpoint and protocol declaration, optional
declarative OAuth, and optional sandboxed Core WASM hooks — as a directory
under `$XDG_CONFIG_HOME/nuo-server/providers/<id>/`.

Every provider surface is a Provider Plugin. `nuo-server` ships no compiled-in
provider table; first-party packages live in independent repositories and are
built, staged, installed, and admitted like any third-party package.

## Delivery and Installation

Provider repositories own source build and package staging:

Run this example from `runnuo/workspace/nuo-server-local/` with `NUO_LIB` set to a [nuo-lib checkout with SDK 0.0.1](../dev/internals/plugins.md).

```bash
(cd ../nuo-ext-commandcode-goat && python3 ../nuo-server-local/scripts/plugin.py build)

# Through the server's public control plane (running server required)
nuo-server plugin install ../nuo-ext-commandcode-goat/dist/commandcode-goat
nuo-server plugin approve provider commandcode-goat   # when Admission requires it
```

`plugin.wasm` is optional for declarative-only packages. The server computes the
package SHA-256 digest on install/scan and enforces Admission before executing
any hook. A package must pass manifest validation, path containment, and digest
checking; an installed package id has exactly one meaning.

The server binary also exposes offline authoring helpers:

```bash
nuo-server plugin init DIR --kind provider
nuo-server plugin check DIR
nuo-server plugin pack DIR --out DEST
```

Server regression packages live under `tests/fixtures/providers`. See the local verification guide (`docs/dev/guides/local-verification.md`) for the offline sandbox suite.

---

## Streaming chat and revocation

The [Studio Chat example](../../../nuo-lib/examples/conversation/README.md) installs a declarative Chat Completions provider. Its manifest contains the API root and static model ID. The instance owner configures the connection and credential separately. For this example the connection is `echo-demo` and the installed provider ID is `studio-chat`.

```sh
nuo-server plugin list --json
nuo-server plugin revoke provider studio-chat
nuo-server plugin list --json
```

Check that `admission` is `revoked`. An explicit denial applies to the provider ID, including connections that use a different name. The chat credential source checks the installed revision and owner decision when resolving authentication. A revoked route rejects subsequent requests from active, resumed and new conversations. The denial survives a restart or package replacement. An already delivered request cannot be recalled. Interrupt an active turn separately.

Review the current package digest and destination before running `nuo-server plugin approve provider studio-chat`. A purely declarative provider returns to `not_required`. Approval of a package with elevated permissions or WASM hooks also grants the access declared by that revision. Uninstalling a provider removes its trust record. Removing and reinstalling a package does not preserve a denial.

This check covers chat requests through an installed provider. User-declared endpoints and separate media, voice and computer grants retain their own controls. To change those grants, update the corresponding owner policies.

## Asynchronous image and video jobs

The [Studio Media example](../../../nuo-lib/examples/media/README.md) includes
a local demonstration service. A declarative provider can add an optional
`[media]` table to `provider.toml`. Supply at least one exact model ID.
These models are separate from the chat catalog.

```toml
[media]
image = "paint-1"
video = "clip-1"
```

The local owner must separately authorize the provider's exact `root_url`
in `media.toml` beside `server.toml`. Only HTTPS and HTTP on a literal loopback
IP are accepted. Omit trailing slashes. The host pins the installed package
digest and destination for each job. Each provider may appear once.

```toml
[[grants]]
provider = "studio-media"
endpoint = "http://127.0.0.1:8911/v1"
```

The adapter uses anonymous HTTP/1 requests. It does not invoke hooks,
forward credentials, follow redirects or fetch URLs in responses.
Providers requiring elevated admission cannot serve this API. Protect the
service separately and use only test prompts with the local demo.

| Request relative to the root | Expected behavior |
| --- | --- |
| `PUT /jobs/{id}` | JSON object with `id`, `kind`, `model` and `prompt`. Treat the UUIDv4 `Idempotency-Key` as unique. Return a 2xx acknowledgement. |
| `GET /jobs/{id}` | HTTP 200 with `application/json`. Return exactly `id` and `status`. Status is `queued`, `running`, `ready`, `failed` or `cancelled`. Limit the response to 4 KiB. |
| `GET /jobs/{id}/content` | HTTP 200 with the complete `image/png` or `video/mp4` file, up to 16 MiB. No ranges or compression. The host checks the container without decoding frames. |
| `DELETE /jobs/{id}` | Idempotent cancellation. A 202 indicates acceptance only. The daemon retries until another 2xx or a missing job (404) acknowledges cancellation, subject to a 60-second retry deadline. |

Nuo checkpoints the ID before submitting. After an uncertain send or
restart, the daemon queries the original ID. It can lose a submission if
interrupted between the checkpoint and the network call. Pending jobs
expire after 24 hours. Local artifacts expire 24 hours after publication.
Only the local owner can retrieve them with `nuo data media download`.
Revoke a job explicitly before removing its grant to make the denial
permanent even if the grant is reinstalled while the daemon is offline.

## Controlled computer use

A provider can propose a single edit at a time to an isolated form. The owner chooses what to share and reviews each edit. Use a declarative provider that requires no admission. Install a `provider.toml` with an exact model ID.

```toml
schema_version = 1
id = "studio-computer"
name = "Studio Computer"
version = "1.0.0"
root_url = "https://studio.example/v1"
catalog = { source = "none" }

[computer]
model = "form-1"
```

The owner must grant this endpoint separately in a private `computer.toml` next to `server.toml`, outside the plugin package. Include exactly one entry for this provider. The endpoint must match `root_url` exactly. Chat, media and voice permissions grant no computer access.

```toml
[[grants]]
provider = "studio-computer"
endpoint = "https://studio.example/v1"
```

Use an HTTPS base URL without a trailing slash, query or fragment. For this example the daemon opens a fresh WebSocket at `wss://studio.example/v1/computer` after the owner [opens a session over local IPC](../reference/wire-protocol.md#controlled-computer-use). A literal loopback IP may use HTTP, which maps to WS. The daemon sends no credentials and never follows redirects or reconnects automatically.

### Respond to an observation

Exchange one JSON object per UTF-8 WebSocket text message. The daemon accepts messages and frames up to 8,192 bytes. Each `observe` message carries the model, a fresh observation ID, the form ID, the selected controls at their original rows and the IDs the owner authorized for proposals. Unshared controls stay on the owner's machine.

```json
{"action":"observe","model":"form-1","observation":"af8df6da-736e-4da4-b49b-e5411d70cf1a","surface":{"id":"dispatch","controls":[{"id":"note","row":1,"label":"Packing note","state":{"kind":"text","value":""}},{"id":"ready","row":3,"label":"Ready for review","state":{"kind":"checkbox","value":false}}]},"operate":["ready"]}
```

Reply once within 30 seconds. Echo the observation ID exactly. To request a change, send one `propose` targeting an ID in `operate`.

```json
{"event":"propose","observation":"af8df6da-736e-4da4-b49b-e5411d70cf1a","operation":{"kind":"click","target":"ready","x":1,"y":3}}
```

- The 72 × 16 form contains 1–16 controls with unique IDs and distinct rows numbered 0–15. Provider, form and control IDs use at most 64 lowercase ASCII letters, digits or single internal hyphens. Labels use 1–24 printable ASCII characters and must contain a non-space character.
- A `click` toggles a checkbox. Match its ID and row (`y`) and hit one of the three cells of `[ ]` or `[x]` at `x` equal to 0, 1 or 2.
- A `set_text` operation replaces a text field with 0–40 printable ASCII characters. For example, `{"kind":"set_text","target":"note","text":"Fragile"}` requires `note` in `operate`. The observation above permits only a click on `ready`.

After proposing, wait for a new observation or disconnection. The daemon sends a single-use approval ticket only to the owner. Approval expires within 30 seconds. Once the owner approves, the daemon applies the reviewed operation and sends a fresh observation with the updated state. The provider never receives the owner's ticket or a separate acknowledgement.

To finish, reply with `done` **instead of** a proposal for that observation. This is the only valid response when `operate` is empty or after 32 approved edits.

```json
{"event":"done","observation":"af8df6da-736e-4da4-b49b-e5411d70cf1a"}
```

### Handle interruption

The owner can finish or take over during setup, while waiting for a proposal or while reviewing it. Either action disconnects the provider and discards any pending review. Manual control stays local for the rest of the session. Stop work immediately on socket loss, even without a final message.

The daemon permits eight concurrent computer sessions. Setup has an eight-second deadline. Manual mode times out after five minutes without an owner command. Stale observation IDs, unsolicited proposals, unexpected fields, invalid targets and expired deadlines terminate the session. The daemon checks the grant and installed package before sending observations, while waiting and before applying approved edits. Revocation or replacement ends automation when detected. Already shared data remains subject to the provider's retention policy.

Try the [loopback computer-use example](../../../nuo-lib/examples/computer-use/README.md).

## Streaming voice

A declarative plugin can opt into live voice. Set an exact model and a nonempty set of supported formats in `provider.toml`. Each format describes 20 ms of signed 16-bit little-endian mono PCM. A 16 kHz frame is 640 bytes and a 24 kHz frame is 960 bytes.

```toml
[voice]
model = "echo-1"
formats = ["pcm16_16000", "pcm16_24000"]
```

The owner separately grants the installed provider's exact `root_url` in a private `voice.toml` next to `server.toml`. Keep this file outside the plugin package. Each provider must have exactly one matching grant. A media or chat permission grants no voice access. Only providers without admission requirements qualify.

```toml
[[grants]]
provider = "studio-voice"
endpoint = "https://studio.example/v1"
```

The daemon opens a fresh WebSocket at `wss://studio.example/v1/voice` for each [consented local connection](../reference/wire-protocol.md#voice-sessions). Use an HTTPS base URL without a trailing slash. A literal loopback IP can use HTTP, mapped to WS. The daemon appends `/voice` and sends no credentials. It never follows redirects, switches endpoints, replays audio or reconnects automatically.

The provider uses UTF-8 JSON text messages of at most 4,096 bytes, one object per message. The first client message gives the model and intersection of offered formats in client order. The peer selects exactly one. Never send samples before negotiation.

```json
{"action":"open","model":"echo-1","formats":["pcm16_16000","pcm16_24000"]}
{"event":"ready","format":"pcm16_16000"}
```

| Client action | Provider event | Rule |
| --- | --- | --- |
| `{"action":"audio","seq":0,"pcm":"…"}` | `{"event":"ack","seq":0}` | Capture waits for the matching acknowledgement. |
| `{"action":"played","seq":0}` | `{"event":"audio","seq":0,"pcm":"…"}` | The provider may initiate playback independently. Wait for the matching played message before sending another frame. |
| `{"action":"finish"}` | `{"event":"ended"}` | Finish follows all capture acknowledgements. Drain remaining playback and wait for the last played message before ending. |
| `{"action":"interrupt"}` or `{"action":"cancel"}` | No confirmation required | Stop immediately on either action or loss of the socket. Release any ongoing work even if no termination message arrived. |

Each direction starts at zero and increments by one after acknowledgement. Replace each ellipsis with canonical padded standard base64 for one negotiated PCM frame. A mismatched format, incorrect sequence, unsolicited acknowledgement, second outstanding frame, unexpected field or malformed message terminates both sides. A service error can be signaled with `{"event":"error","code":"unavailable"}`. Clients receive a generic error code. Provider diagnostics stay out of the voice stream.

The daemon allows eight simultaneous sessions. Setup has an eight-second deadline. Each outstanding frame has a five-second acknowledgement deadline, independent of traffic in the other direction. Sessions close after 30 seconds without application messages. The daemon checks the grant and installed revision before transmitting audio in either direction and periodically during streaming. Removing the grant or replacing the package closes the session once detected. Already delivered audio cannot be recalled. Providers are responsible for their own retention and billing practices.

See the [runnable loopback example](../../../nuo-lib/examples/voice/README.md) for a synthetic tone test.

## 1. Package Layout

Each Provider Plugin is a self-contained directory whose name is a strict kebab-case `id`:

```text
~/.config/nuo-server/providers/opencode-go/
├── provider.toml      # Required manifest (schema_version = 1)
└── plugin.wasm        # Optional Core WASM module (path-contained)
```

- Provider package ids must be unique; `/provider` subcommands (`list`, `approve`, `revoke`, `reload`) manage installed packages.
- Relative paths (such as `wasm.module`) are validated lexically and canonically to stay strictly inside the plugin directory.

---

## 2. Manifest Format (`provider.toml`)

```toml
schema_version = 1
id = "opencode-go"
name = "OpenCode Go"
version = "0.0.1"
description = "OpenCode Go subscription with live model discovery"

root_url = "https://opencode.ai/zen/go/v1"
default_protocol = "openai-responses" # openai-chat-completions | openai-responses | anthropic-messages | google-generate-content | google-interactions
dialect = "portable"           # standard | deepseek | openrouter | portable
user_agent = "opencode/2.0.32"
display_policy = "structural"  # native | structural
responses_state = "stateless"  # stateless | stored
retry_profile = "relay"        # standard | conservative | relay

[session_headers]
"x-opencode-session" = "{session_id}"
"x-opencode-client" = "cli"
"x-opencode-request" = "req_{request_id}"

[catalog]
source = "wasm" # endpoint | wasm | none

[auth]
api_key_env = "OPENCODE_API_KEY"

# Optional vendor-neutral netune transport profile (default: auto ALPN, stock rustls).
# Declaring a non-standard transport profile requires explicit Admission.
# [transport]
# http_version = "auto"       # auto | http1-only
# tls_profile = "go-tls"      # optional named netune TLS/H2 profile
# h1_profile = "go-h1"        # optional named netune HTTP/1.1 header profile
#
[transport.unary]
http_version = "http1-only" # optional override for control-plane / unary calls

# Optional declarative OAuth (wired into nuo_model_routing::auth)
# [auth.oauth]
# flow = "pkce" # pkce | device
# client_id = "..."
# authorize_url = "https://..."
# token_url = "https://..."
# scopes = ["openid", "offline_access"]

# Optional Core WASM extension
[wasm]
module = "plugin.wasm"
hooks = ["fetch_catalog", "fetch_usage"] # fetch_usage | fetch_catalog | exchange_credential | reshape_body | encode_body | sign_request | transform_event
timeout_ms = 15000
max_memory_bytes = 16777216
max_fuel = 50_000_000

[permissions]
allow_domains = ["opencode.ai"]
env_vars = []
raw_credential = false # Default false: host injects credentials on allowlisted http_request calls
```

---

## 3. Authoring WASM Provider Hooks (`nuo_provider_abi_v1`)

Modules compile to `wasm32-unknown-unknown` and run inside Nuo's pure-Rust `wasmi` interpreter (`nuo_plugin_host::wasm`) with zero ambient WASI syscalls, bounded linear memory, and deterministic fuel metering.

### Required Guest Exports

- `memory`: exported linear memory.
- `nuo_alloc(len: i32) -> i32`: allocate `len` bytes.
- `nuo_provider_call(ptr: i32, len: i32) -> i64`: receive UTF-8 JSON `{"hook":"<name>","input":{...}}` and return packed `(out_ptr << 32) | out_len` pointing to `{"ok": <json>}` or `{"err": "<reason>"}`.
- `nuo_dealloc(ptr: i32, len: i32)` *(optional)*.

### Capability-Gated Host Imports (`"nuo_host"`)

- `log(level, ptr, len)`
- `env_get(key_ptr, key_len, out_ptr_ptr, out_len_ptr) -> i32` (gated by `permissions.env_vars`)
- `http_request(req_ptr, req_len, out_ptr_ptr, out_len_ptr) -> i32` (gated by `permissions.allow_domains` on initial request and redirects, SSRF-guarded; set `"use_connection_auth": true` so the host injects `Authorization: Bearer <token>` without exposing the raw secret to guest memory; the request carries the manifest's `user_agent`)
- `state_get(key_ptr, key_len, out_ptr_ptr, out_len_ptr) -> i32` — read one conversation-state key; `0` with a value written to the out buffer, or non-zero when unset
- `state_set(key_ptr, key_len, val_ptr, val_len) -> i32` — write one conversation-state key durably; non-zero is a refusal (see below)

### Declared Model Baselines

A provider with a static catalog can declare model IDs and their capabilities. OpenCode Go discovers both through its catalog hook.

```toml
models = ["acme-large", "acme-small"]

[[baselines]]
id = "acme-large"
family = "acme"
context_window = 1_000_000
thinking = true
tool_call = true
vision = true
effort_levels = ["low", "high"]

[[baselines]]
id = "acme-small"
context_window = 32_768
vision = false
```

These reach `nuo_protocol::model::resolve`, which is what request-time capability
decisions consult. Precedence: a compiled baseline of the same id wins, then a
live catalog observation, then this declaration, then the generic fallback.
`effort_levels` is typed — a misspelled depth is a validation error, not a ladder
that silently never matches — and so is `reasoning`: a boolean cannot express the
difference between "omission means off" and "this model cannot be switched off",
so declare the encoding (`"adaptive"`, `"adaptive_always_on"`,
`"adaptive_on_by_default"`, `"manual"`, `"reasoning_content"`,
`"reasoning_summary"`).

### Session Headers

A relay that wants per-conversation stickiness declares it; the transport renders
it and never recognizes the surface:

```toml
[session_headers]
"x-session-affinity" = "{session_id}"   # the conversation's sticky id
"x-relay-request"    = "req_{request_id}" # a fresh per-request id
"x-relay-client"     = "cli"              # no placeholder → literal
```

One render mints one request id across every template that asks for it. A surface
with no `[session_headers]` sends none, whatever its id or base URL.

### Rate Cards

A surface that bills per token declares its published prices:

```toml
[[pricing]]
models  = ["acme-large", "acme-large-2024"]   # exact wire ids, incl. retired aliases
matches = ["acme-large-*"]                    # globs, for relay spellings
[pricing.card]
currency = "USD"
[[pricing.card.tiers]]
input_standard_nano_per_m = 300_000_000
cache_read_nano_per_m     = 6_000_000
cache_write_nano_per_m    = 0
output_standard_nano_per_m = 1_200_000_000
```

Exact ids are tried across every row before any pattern, so a row above cannot
shadow a specific one. A relay that serves `acme/acme-large` resolves through the
`acme` package — the namespace names the publisher. An id no package prices stays
unpriced, which surfaces as "unknown", not as a borrowed rate.

Add `[pricing.card.off_peak]` with `tiers` and a `schedule` for a discount
window; a schedule needs at least one `peak_windows` entry, because a schedule
with none would price the whole day at the discount rate.

A subscription or quota plan declares no `[[pricing]]` at all — it is not
token-billed.

### Conversation State

A surface that must remember something across turns — a gateway's session id, a per-round request ledger, a sticky route token — stores it through `state_get` / `state_set` instead of inventing a core table.

- **The host owns the scope.** Every call is scoped to (this plugin, this connection, this conversation); the guest only chooses opaque key names. Two connections to the same surface never share a ledger, so a session id minted under one account cannot be replayed under another.
- **A scope-less call is refused.** Control-plane hooks (`fetch_catalog`, `fetch_usage`, `exchange_credential`) run outside a conversation: `state_set` fails there, and a plugin must treat that as "the ledger does not exist" rather than continuing as if it had persisted.
- **A write is durable when it returns.** A hook that persists a ledger and then builds the request does not race its own state.
- Limits: 256-byte keys, 64 KiB values.

### Hook Reach

Two hook families reach the wire through the host's request/response pipeline:

| Direction | Hooks | Input | Output |
| :--- | :--- | :--- | :--- |
| Outbound | `reshape_body` | `{ body, model, project }` | `{ body, identity_headers }` |
| Outbound | `encode_body` | `{ body_base64 }` | `{ body_base64 }` |
| Outbound | `sign_request` | `{ body_base64, token? }` | `{ url?, headers }` |
| Inbound (stream) | `transform_event` | `{ event_type, data }` | `{ kind: "delta" \| "skip" \| "terminal" \| "upstream_fault", … }` |
| Inbound (unary) | `parse_response` | `{ body }` | a canonical completion object |
| Inbound (failure) | `map_error` | `{ status, body }` | `{ kind, message, retry_after_ms? }`, or `null` to defer |

`reshape_body` receives the wire model and the credential's companion project
because an envelope is not a pure function of the body: Cloud Code stamps both.
`map_error` returning `null` is a *decline*, not a failure — the executor's own
classification then applies, which is the right answer for a surface with nothing
to add.

A manifest that declares one of these on a protocol whose executor carries no
pipeline is **rejected at validation, naming the hook and the protocol**, rather
than accepted and silently ignored. A hook that never fires is indistinguishable
from one that works, which is why the check is mechanical.

Currently pipelined protocols: `openai-chat-completions` and
`google-generate-content`. Control-plane hooks (`fetch_usage`, `fetch_catalog`,
`exchange_credential`) are host-invoked and available on every protocol.

---

## 4. Managing and Approving Provider Plugins

- `/provider` or `/provider list`: list installed Provider Plugins with their hooks and Admission status.
- `/provider approve <id>`: approve the plugin's current SHA-256 content digest.
- `/provider revoke <id>`: revoke admission (fails closed immediately).
- `/provider reload`: re-scan `$XDG_CONFIG_HOME/nuo-server/providers/` and sync plugin specs. The installed set is a process snapshot, so a package copied in by another process becomes visible only after this command or a restart — that is the price of never reading and hashing a package on the model path.

Pure-declarative plugins (no `[wasm]` and no elevated `[permissions]`) require no Admission approval. Whenever `provider.toml` or `plugin.wasm` changes, its SHA-256 digest shifts and Nuo fails closed (`changed`) until you run `/provider approve <id>` again.

## Catalog and image behavior

A package can declare `model_namespace` and baselines to supplement gateway models that
advertise supported endpoints. A unique baseline can match either the model name or
a namespaced ID, ignoring ASCII case. The gateway retains the original request ID,
authentication, request dialect and pricing. Missing or ambiguous matches leave the
gateway metadata and framework defaults in effect.

Declare `vision` on a baseline only when known. Explicit connection settings take
priority over the remote catalog, followed by baselines. With automatic vision
selection, a request rejected for image input may be retried once without images.
After a successful retry, image input pauses for 15 minutes on that thread's route.
Explicitly enabling vision disables this fallback.
