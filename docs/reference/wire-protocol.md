# Nuo Wire 50

The [Wire definitions](../../../nuo-lib/crates/nuo-protocol/src/wire.rs) specify the envelopes. The [independent JavaScript consumer](../../tests/daemon-smoke.mjs) exercises the handshake, controls, subscriptions and concurrent requests. Run it against an isolated instance with `python3 scripts/check_wire.py` after building the server.

## Discovery and transports

Use `nuo-server --print-discovery-path` to locate the private discovery record. Validate process identity and the protocol number before dialing. Treat the record as a secret. A local Unix endpoint has this shape.

```json
{"kind":"unix_socket","address":"/run/user/1000/nuo-server/server.sock"}
```

Read the endpoint from `local_endpoint`. Native sockets and Windows named pipes carry a four-byte big-endian length followed by that many bytes of UTF-8 JSON, up to 64 MiB. Each WebSocket text message carries one JSON object. Use TLS outside loopback. Send credentials with an Authorization bearer header or the `bearer.<token>` subprotocol. Plugin inventory and mutations require owner IPC even on authenticated loopback connections.

## Handshake and control

Each connection starts with a Hello. Declare either `Interactive` or `Autonomous`. Both peers require protocol 50. The optional client product version is diagnostic metadata. Reject a mismatched protocol with `protocol_mismatch` and close the connection.

```json
{"type":"Hello","protocol":50,"posture":"Interactive","monitor":{"watch":true,"include_idle":true}}
```

Read ServerHello and its initial monitor snapshot when requested. During initialization, wait for a ServerPhaseChanged monitor event indicating ready or reloading. Treat failed and draining as terminal for admission.

```json
{"type":"Control","request_id":1,"request":{"verb":"create_thread","project":"/path/on/server"}}
```

`project` is an optional **absolute directory path on the server**. When supplied (in `create_thread` or `Subscribe`), the server validates that the path is absolute, exists, and is a directory on its own host; relative or missing paths are refused. When omitted, a fresh thread is created unbound (`workspace: None`) rather than guessing the daemon's own working directory.

Match ControlReply by request_id. Check ok before using thread_id. Controls and subscriptions share a connection-local request ID space. Correlate Error frames by request_id when present.

Use the session-free `get_server_endpoints` control to inspect a listener, including when no thread is active. Decode ControlReply.payload as a JSON string carrying tcp_port, tcp_active and an optional local_endpoint. Only owner IPC can see the local address. Reports never include credentials. The local supervisor owns server reload, shutdown and listener changes.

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
