#!/usr/bin/env node
// Independent Wire 54 consumer. Use scripts/check_wire.py for a private daemon.
const VERSION = process.env.CLIENT_VERSION ?? "0.0.1";
const PROTOCOL_VERSION = 54;
const BASE = (process.env.DAEMON_URL ?? "http://127.0.0.1:9800").replace(/\/+$/, "");
const WS_URL = BASE.replace(/^http:/, "ws:").replace(/^https:/, "wss:");
const TOKEN = process.env.DAEMON_TOKEN ?? "";
let step = "startup";
const timer = setTimeout(() => fail(step, "timeout"), 30_000);

function fail(where, why) {
  console.error(`FAIL [${where}]: ${why}`);
  process.exit(1);
}

function ok(msg) {
  console.log(`ok: ${msg}`);
}

/**
 * Open a socket, send one Hello, and resolve once the socket is open.
 *
 * Frames are buffered from the first message: the server sends
 * `Subscribed` + `ThreadSnapshot` + `Ready` back-to-back, and a listener
 * attached after the first `await` would lose the later frames.
 */
function connect(hello, { token = TOKEN } = {}) {
  return new Promise((resolvePromise, reject) => {
    const ws = new WebSocket(WS_URL, token ? [`bearer.${token}`] : []);
    ws.frames = [];
    ws.waiters = [];
    const rejectOnce = () => reject(new Error("handshake refused"));
    ws.onerror = rejectOnce;
    ws.onclose = (e) => {
      if (!e.wasClean) rejectOnce();
    };
    ws.addEventListener("message", (e) => {
      const frame = JSON.parse(e.data);
      const idx = ws.waiters.findIndex((w) => w.predicate(frame));
      if (idx >= 0) {
        const [waiter] = ws.waiters.splice(idx, 1);
        clearTimeout(waiter.timer);
        waiter.resolve(frame);
      } else {
        ws.frames.push(frame);
      }
    });
    ws.onopen = () => {
      ws.send(JSON.stringify({ type: "Hello", posture: "Interactive", ...hello }));
      resolvePromise(ws);
    };
  });
}

function nextFrame(ws, predicate, label) {
  const buffered = ws.frames.find(predicate);
  if (buffered) {
    ws.frames.splice(ws.frames.indexOf(buffered), 1);
    return Promise.resolve(buffered);
  }
  const errorFrame = ws.frames.find(
    (f) => f.type === "Error" && !predicate({ type: "Error" }),
  );
  if (errorFrame) {
    return Promise.reject(new Error(`${label}: error frame: ${errorFrame.message}`));
  }
  return new Promise((resolvePromise, reject) => {
    const timer = setTimeout(() => {
      const i = ws.waiters.findIndex((w) => w.resolve === resolvePromise);
      if (i >= 0) ws.waiters.splice(i, 1);
      reject(new Error(`${label}: timeout; buffered=${JSON.stringify(ws.frames.map((f) => f.type))}`));
    }, 10_000);
    ws.waiters.push({ predicate, resolve: resolvePromise, timer, label });
  });
}

async function main() {
  step = "healthz";
  const health = await fetch(`${BASE}/healthz`).then((r) => r.json());
  if (typeof health.version !== "string" || typeof health.auth !== "boolean") {
    fail(step, `unexpected payload ${JSON.stringify(health)}`);
  }
  if (health.auth && !TOKEN) fail(step, "server requires a token but DAEMON_TOKEN is unset");
  ok(`healthz ${JSON.stringify(health)}`);

  step = "version rejection";
  const incompatible = await connect({ protocol: PROTOCOL_VERSION - 1 });
  const refusal = await nextFrame(incompatible, (f) => f.type === "Error", step);
  if (refusal.code !== "protocol_mismatch") fail(step, "expected protocol_mismatch");
  incompatible.close();
  ok("older protocol refused");

  step = "monitor";
  const monitor = await connect({
    protocol: PROTOCOL_VERSION,
    version: VERSION,
    monitor: { watch: true, include_idle: true },
  }).catch((e) => fail(step, e.message));
  const hello = await nextFrame(monitor, (f) => f.type === "ServerHello", "server hello").catch(
    (e) => fail(step, e.message),
  );
  if (!hello.monitor || !Array.isArray(hello.monitor.threads)) {
    fail(step, "ServerHello carried no monitor snapshot");
  }
  ok(`monitor snapshot (threads=${hello.monitor.threads.length})`);

  async function readyConnection() {
    const socket = await connect({ protocol: PROTOCOL_VERSION, version: VERSION });
    const ack = await nextFrame(socket, (f) => f.type === "ServerHello", "server hello");
    if (ack.protocol !== PROTOCOL_VERSION || !["ready", "reloading"].includes(ack.phase.phase)) {
      fail(step, "expected a ready Wire 54 peer");
    }
    return socket;
  }

  step = "create_thread";
  const control = await readyConnection().catch((e) =>
    fail(step, e.message),
  );
  control.send(
    JSON.stringify({
      type: "Control",
      request_id: 1,
      request: { verb: "create_thread", project: process.cwd() },
    }),
  );
  const reply = await nextFrame(control, (f) => f.type === "ControlReply", "control").catch((e) =>
    fail(step, e.message),
  );
  if (reply.request_id !== 1 || !reply.ok || !reply.thread_id) fail(step, reply.error ?? "no thread_id");
  ok(`create_thread → ${reply.thread_id}`);

  step = "owner IPC boundary";
  control.send(
    JSON.stringify({
      type: "Control",
      request_id: 2,
      request: { verb: "reload_plugins", kind: "provider" },
    }),
  );
  const denied = await nextFrame(
    control,
    (f) => f.type === "ControlReply" && f.request_id === 2,
    step,
  ).catch((e) => fail(step, e.message));
  if (denied.ok || denied.code !== "owner_ipc_required") {
    fail(step, "expected WebSocket plugin mutation to be denied");
  }
  ok("authenticated WebSocket cannot reload host plugins");

  step = "endpoint inspection";
  control.send(JSON.stringify({
    type: "Control", request_id: 3, request: { verb: "get_server_endpoints" },
  }));
  const endpoints = await nextFrame(control,
    (f) => f.type === "ControlReply" && f.request_id === 3, step);
  if (!endpoints.ok) fail(step, "endpoint inspection failed");
  const report = JSON.parse(endpoints.payload);
  if (!report.tcp_active || !report.tcp_port || report.local_endpoint != null || "token" in report) {
    fail(step, "wrong listener state or private fields exposed");
  }
  ok("threadless endpoint inspection excludes credentials and local paths");

  step = "attach";
  const session = await readyConnection().catch((e) =>
    fail(step, e.message),
  );
  let latest = 0;
  const send = (frame) => session.send(JSON.stringify(frame));
  async function subscribe(thread_id, request_id) {
    send({ type: "Subscribe", request_id, target: { kind: "attach", id: thread_id } });
    const ack = await nextFrame(session, (f) => f.type === "Subscribed", "subscribed");
    if (ack.request_id !== request_id || ack.thread_id !== thread_id ||
        !Number.isSafeInteger(ack.generation) || ack.generation <= latest) {
      fail(step, "incorrect subscription or reused generation");
    }
    latest = ack.generation;
    const routed = (f) => f.type === "Response" &&
      f.thread_id === thread_id && f.generation === ack.generation;
    const snap = await nextFrame(session, (f) => routed(f) && f.response?.ThreadSnapshot, "snapshot");
    const harness = snap.response.ThreadSnapshot.harness_state;
    if (!harness || harness.role !== "developer" || harness.agent_name !== "Developer") {
      fail(step, `expected harness_state with role=developer and agent_name=Developer, got ${JSON.stringify(harness)}`);
    }
    await nextFrame(session, (f) => routed(f) &&
      f.response?.ThreadPhase?.phase?.phase === "ready", "ready");
    return ack;
  }

  async function complete({ thread_id, generation }, request_id) {
    send({
      type: "Request", thread_id,
      request: { CompleteComposer: { request_id, text: "/mod", cursor: 4 } },
    });
    const result = await nextFrame(session, (f) =>
      f.type === "Response" && f.response?.ComposerCompletions?.request_id === request_id,
      "completion");
    const item = result.response.ComposerCompletions.items.find((i) => i.label === "/models");
    if (result.thread_id !== thread_id || result.generation !== generation ||
        item?.insert_text !== "/models" || item.replace_start !== 0) {
      fail(step, "incorrect completion or response route");
    }
  }

  const first = await subscribe(reply.thread_id, 2);
  step = "thread capabilities";
  send({ type: "Request", thread_id: first.thread_id, request: "QueryThreadContext" });
  const context = await nextFrame(session, (f) => f.type === "Response" &&
    f.thread_id === first.thread_id && f.generation === first.generation &&
    f.response?.ThreadContext, step);
  const { skills, tools, mcp } = context.response.ThreadContext;
  if (![skills, tools, mcp].every(Array.isArray)) fail(step, "missing inventory");
  if (process.env.NUO_TEST_SKILL) {
    const skill = skills.find((item) => item.name === process.env.NUO_TEST_SKILL);
    const connector = mcp.find((item) => item.name === "fixture");
    if (!skill?.enabled || skill.session_disabled !== false ||
        skill.allow_implicit_invocation !== true || "body" in skill ||
        JSON.stringify(context).includes("Private fixture body")) {
      fail(step, "missing skill policy or private instructions exposed");
    }
    if (connector?.state !== "disabled" || connector.tool_names.length ||
        "failure" in connector || "connected" in connector) {
      fail(step, "incorrect MCP state");
    }
  }
  send({ type: "Request", thread_id: first.thread_id,
    request: { ToggleSkill: { name: "sample", enabled: false } } });
  const skillDenied = await nextFrame(session, (f) => f.type === "Error", step);
  if (skillDenied.code !== "owner_ipc_required") fail(step, "skill toggle reached the driver");
  send({ type: "Control", request_id: 53,
    request: { verb: "preview_skill", thread_id: first.thread_id, name: "sample" } });
  const preview = await nextFrame(session, (f) => f.type === "ControlReply" && f.request_id === 53, step);
  if (preview.ok || preview.code !== "owner_ipc_required" || preview.payload != null) {
    fail(step, "expected a private preview refusal");
  }
  send({ type: "Control", request_id: 54, request: {
    verb: "manage_skill_package", request: { action: "list", target: { scope: "user" } },
  } });
  const packages = await nextFrame(session, (f) => f.type === "ControlReply" && f.request_id === 54, step);
  if (packages.ok || packages.code !== "owner_ipc_required" || packages.payload != null) {
    fail(step, "expected a private skill inventory refusal");
  }
  send({ type: "Control", request_id: 55,
    request: { verb: "manage_bundle", request: { action: "list" } } });
  const bundles = await nextFrame(session, (f) => f.type === "ControlReply" && f.request_id === 55, step);
  if (bundles.ok || bundles.code !== "owner_ipc_required" || bundles.payload != null) {
    fail(step, "expected a bundle inventory refusal");
  }
  ok("thread inventory readable, bundle and skill management refused on WebSocket");
  send({ type: "Request", request: "EndThread" });
  const invalid = await nextFrame(session, (f) => f.type === "Error", "missing address");
  if (invalid.code !== "invalid_frame") fail(step, "accepted an unaddressed request");
  ok("unaddressed EndThread refused");
  send({
    type: "Request", thread_id: first.thread_id,
    request: { CompleteInput: { request_id: 6, input: "/mod", cursor: 4 } },
  });
  const obsolete = await nextFrame(session, (f) => f.type === "Error", "legacy request");
  if (obsolete.code !== "invalid_frame") fail(step, "accepted a legacy request");
  ok("obsolete completion request refused");
  step = "client preferences";
  // A new, unconfigured thread can publish its initial picker error after
  // Ready. Leave that unrelated frame buffered and check every other error.
  const pickerError = "Model '' on '' is unavailable or unconfigured.";
  for (const request of [
    { UpdateTuiLayout: "local-layout" },
    { UpdateTuiColorScheme: { name: "local-theme", custom: { accent: "local-color" } } },
  ]) {
    send({ type: "Request", thread_id: first.thread_id, request });
    const result = await nextFrame(session, (f) =>
      f.type === "Response" && f.thread_id === first.thread_id && f.generation === first.generation &&
      ((f.response?.Error && f.response.Error !== pickerError) ||
        f.response?.TuiLayoutUpdated || f.response?.TuiColorSchemeUpdated), step);
    if (result.response.Error !== "Terminal preferences are local to the client") {
      fail(step, "expected a refusal without echoing client preferences");
    }
  }
  ok("retired terminal preference requests refused");
  await complete(first, 7);
  ok("composer completion");
  step = "resubscribe";
  send({ type: "Unsubscribe", thread_id: first.thread_id });
  const replacement = await subscribe(first.thread_id, 3);
  await complete(replacement, 8);
  ok("fresh generation after unsubscribe");

  step = "multiplex";
  control.send(JSON.stringify({
    type: "Control", request_id: 4,
    request: { verb: "create_thread", project: process.cwd() },
  }));
  const other = await nextFrame(control,
    (f) => f.type === "ControlReply" && f.request_id === 4, step);
  if (!other.ok || !other.thread_id || other.thread_id === first.thread_id) {
    fail(step, "expected a second thread");
  }
  const second = await subscribe(other.thread_id, 5);
  send({
    type: "Request", thread_id: first.thread_id,
    request: { QueueSnapshot: { thread_id: second.thread_id } },
  });
  const crossed = await nextFrame(session, (f) => f.type === "Error", "crossed queue");
  if (crossed.code !== "invalid_frame") fail(step, "accepted conflicting thread addresses");
  ok("conflicting queue address refused");

  // The caller and a passive watcher must retire the same thread on
  // their own independent connection-local generations.
  control.send(JSON.stringify({
    type: "Subscribe", request_id: 5, target: { kind: "attach", id: first.thread_id },
  }));
  const watcher = await nextFrame(control, (f) => f.type === "Subscribed" &&
    f.request_id === 5 && f.thread_id === first.thread_id, "watcher");
  const concurrent = complete(second, 9);
  send({ type: "Request", thread_id: first.thread_id, request: "EndThread" });
  const exit = await nextFrame(session,
    (f) => f.type === "Response" && f.response === "Exit", "terminal event");
  if (exit.thread_id !== first.thread_id || exit.generation !== replacement.generation) {
    fail(step, "terminal event escaped its subscription");
  }
  await nextFrame(control, (f) => f.type === "Response" && f.response === "Exit" &&
    f.thread_id === watcher.thread_id && f.generation === watcher.generation, "watcher exit");
  await concurrent;
  send({ type: "Request", thread_id: first.thread_id, request: "EndThread" });
  const retired = await nextFrame(session, (f) => f.type === "Error", "retired route");
  if (!retired.message.includes("active subscription")) fail(step, "route retained after Exit");
  control.send(JSON.stringify({
    type: "Request", thread_id: watcher.thread_id, request: "EndThread",
  }));
  const watcherRetired = await nextFrame(control, (f) => f.type === "Error", "watcher retired");
  if (!watcherRetired.message.includes("active subscription")) fail(step, "watcher retained route");
  ok("Exit retired the addressed route on both connections");
  await complete(second, 10);
  send({ type: "Unsubscribe", thread_id: second.thread_id });
  ok("independent subscriptions through EndThread");
  for (const socket of [session, control, monitor]) socket.close();
  clearTimeout(timer);
}
main().catch(error => fail(step, error.message));
