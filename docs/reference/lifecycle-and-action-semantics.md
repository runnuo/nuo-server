# Lifecycle and Action Semantics Reference

## Entity Tiers

- **Client**: an ephemeral viewport (TUI tab, headless run, desktop window)
  attached over Wire.
- **Thread**: durable conversational state with an active driver while hosted;
  history survives detach, stop, and restart.
- **Server**: single-instance coordinator owning listeners, thread hosting,
  provider connections, plugin lifecycle, storage writer, and drain.

## Client Actions

- **New thread** creates a fresh thread and mounts it in a new tab.
- **Close tab** detaches the view; a running hosted thread continues. Closing the
  last tab lands on the empty desk, not a server shutdown.
- **Quit** leaves the client only; the server keeps running under its supervisor.
- **Thread picker / attach** selects an existing thread and resumes its driver or
  loads durable history.
- **Thread stop** ends a resident driver without deleting durable history.
- **Thread rm** permanently removes durable history in the selected scope.

## Server and Thread Lifecycle

- A server publishes discovery only after listeners bind, then progresses through
  initialization stages to `Ready`.
- Drain stops accepting new work, tells attached clients, and completes within the
  configured grace budget.
- A thread round stops via explicit interrupt with a durable `RoundInterrupt`
  reason; omission (not a synthetic message) is the model-facing signal.
- Process lifecycle is owned by the supervisor: systemd user units on Linux,
  or a foreground supervisor in containers/dev sandboxes. Installation scripts
  own unit registration; the `nuo-server` binary has no service subcommand.

## Related

- [Wire Protocol](wire-protocol.md)
- [Interrupt Semantics](../explanation/interrupt-semantics.md)
- [State Model](state-model.md)
