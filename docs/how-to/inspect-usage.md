# How to Inspect Token Usage

Read cross-session token consumption and per-session context accounting.

---

## 1. Cross-Session Usage

View token consumption aggregated across all sessions — daily tokens, spend, and per-provider/model breakdowns:

```text
Alt-k → Usage Statistics
```

Cross-session usage is **account-wide**, so it is a palette surface rather than a composer
spelling: typing `/usage` in a thread is refused with a pointer here. The thread's own
accounting is `/stats`.

Model usage is decoupled from thread lifecycles: it queries the durable store (`data/usage/`) over the session-free control plane. It can be inspected cold from the dashboard (`u` toggle) or from the usage surface even when zero threads are running.

Usage is a reporting surface only: it never mutates a provider's billing ledger.

---

## 2. Session Context Accounting

For the current thread, inspect context-window pressure and streaming throughput (tokens per second, time-to-first-token):

```text
/stats
```

For a latency waterfall of the current session's turns, use `/trace`.

---

## 3. Provider Allowances

Provider quota (sliding-window allowances, credit balances, and account pools) has its own dashboard, separate from usage accounting:

```text
Alt-k → Provider Quotas
```

The dashboard opens scoped to every provider; pick one row to scope it (for example
`google-antigravity`). Provider connections themselves are managed from the Connections surface
(palette → Connections, or `a` in the model picker).

Quota and usage are deliberately separate domains: quota reflects provider-enforced allowances, while usage reflects Nuo-side accounting.

---

## Related

- [Connect a Model Provider](connect-a-provider.md)
- [Reference: Lifecycle and Action Semantics](../reference/lifecycle-and-action-semantics.md)
