# Interrupt Semantics

An interrupt targets a **round**, scoped to the scene where it was issued. A
zoomed subagent's interrupt stops the subagent's round, not the outer turn.

## What Is Recorded

When a round stops before its natural terminal path, the server records a durable
`RoundInterrupt` with a closed reason (`User`, `Superseded`, `Terminated`,
`Error`). The record is re-projected into transcript views on resume so an
operator can see why the round stopped.

`RoundInterrupt` is not a conversation message:

- it never enters the model window or archived transcript,
- it never reaches the model,
- it costs no context tokens.

Omission is the model-facing signal; a control-plane fact is recorded for the
human, never confabulated as a synthetic user/assistant message.

## Cleanup Paths

- A plain user interrupt unwinds the round and lets its own cleanup run.
- A superseded round (for example a newer message replaces it) suppresses stale
  cleanup, which is why the durable interrupt record exists.

## Related

- [Lifecycle and Action Semantics](../reference/lifecycle-and-action-semantics.md)
- [Command Records and Receipts](command-records-and-receipts.md)
