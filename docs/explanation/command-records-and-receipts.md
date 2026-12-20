# Command Records and Receipts

Slash commands either **act** on durable thread state or **read** the current
world. Only acts are written into the thread's durable command ledger; readings
return a receipt to the client without pretending the measurement is still true
later.

| Class | Examples | Remembered in thread |
| :--- | :--- | :--- |
| Act | `/auto-approve on`, `/role ops`, `/trust deny`, `/compact`, `/fork` | yes |
| Reading | `/stats`, `/context`, `/jobs`, `/diff`, `/search`, `/status` | no (client receipt) |
| Topology control | `/threads <id>`, thread switch | thread metadata, not dialogue |

The class is declared once beside the built-in command definition and drives
completion, help, dispatch, and persistence. A reading answers immediately and
may appear in the client's retained receipt log, but it never becomes a
conversation row that claims stale state is current.

## Audit Value

"Every act that changed this thread" is a complete, reviewable subject. A
resumed transcript that shows `/auto-approve on` or a `/trust` grant can rely on
that row as a past decision; it nevercontains a frozen token count or task table
presented as current state.

## Related

- [Interrupt Semantics](interrupt-semantics.md)
- [Security Model](security-model.md)
