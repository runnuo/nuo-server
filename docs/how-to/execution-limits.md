# Limit concurrent work in a session

Set the following values in `agent.toml` to control how many operations may run
at once. These are the defaults. You can omit either key or the entire table.

```toml
[execution]
max_concurrent_agents = 32
max_concurrent_tools = 128
```

The server reads these values when it builds a root agent. Restart the server
and open a new session to use edited settings. Existing agents keep their limits.

- `max_concurrent_agents` counts foreground and background children together.
  The root does not occupy a slot. Set it to 0 to disable delegation.
- `max_concurrent_tools` must be positive. The root and all its children share
  these slots, including reads started while the model is streaming. Permission
  prompts and the built-in delegation coordinator leave slots free for other work.
  Each independent root session has its own capacity.

When all slots are busy, calls wait for capacity. For example, if 200 independent
reads are ready in an otherwise idle session, up to 128 can run while the
remaining 72 wait. Conflicting file accesses within a batch still wait for
earlier operations. A tool's own timeout starts after admission.

When a child slot opens, the server rechecks the parent's permission to
delegate, the requested role and its current approval. This applies to
foreground and background `spawn_agent` calls. Scheduled children share the
same slots and have their own admission check. Revoking a queued role or
changing its installed files blocks dispatch. Approval after a refusal
allows a fresh request. It does not replay the refused call or recall a
prompt already sent to a model. See the [three-role example](../../../nuo-lib/examples/collaboration/README.md).

These settings leave the number of calls in a model response and the total
number of turns unchanged. The optional `[agent]` setting `hard_stop_turns`
defaults to 0, which leaves the round uncapped.
