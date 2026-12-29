# How to Connect a Model Provider

Authenticate a model provider so Nuo can route agent turns to it, then verify the connection is live.

---

## Upgrading renamed providers

| Previous plugin ID | Current plugin ID | Display name |
| --- | --- | --- |
| `google-antigravity` | `antigravity` | Google Antigravity |
| `openai-codex` | `chatgpt-plan` | ChatGPT Plan |
| `deepseek` | `deepseek-api` | DeepSeek API |
| `glm-coding-cn` | `glm-coding-plan-cn` | GLM Coding Plan (CN) |
| `openrouter` | `openrouter-api` | OpenRouter API |

Install and approve the new plugin separately. In Connections, create a connection with the new template, authenticate it and verify its model list. Switch defaults and any provider-specific model settings to the new connection and provider ID before retiring the old connection and plugin. Keep upstream model IDs and namespaces such as `deepseek/` unchanged.

## Before You Start

Choose the invitation lane your provider account uses:

- **Local Direct (OAuth)**: authenticate through the provider's OAuth login flow; Nuo holds the resulting token and calls the vendor host directly.
- **Local Direct (static)**: you hold a provider-issued API key (BYOK).
- **Subscription Proxy**: the control plane holds vendor credentials and bills subscription credits; the client never sees a vendor key.

The lanes are strictly exclusive per connection: pasting an API key into a subscription connection downgrades it to a static-key connection (`[INV-LANE-01]`).

---

## 1. Open the Connections Surface

Launch the interactive interface and open the connection manager from the slash-command palette:

```bash
nuo
```

Then, inside the interface, run:

```text
/connections
```

This scene lists existing provider connections, their lane, and their live status.

---

## 2. Add or Authenticate a Provider

Add a new connection from the same scene. For OAuth-lane providers, the client reports the authorization URL, completes the login, and stores the resulting token in the state store (never as plaintext in a config file). For static-key providers, supply the key through the same form.

### Provider-Specific Login Shapes

Each curated OAuth lane surfaces the vendor's *own* login protocol, not a generic form:

| Provider | Login surface | What you'll see |
| :--- | :--- | :--- |
| `chatgpt-plan` | Browser PKCE | Loopback callback binds `127.0.0.1:1455`; browser opens, Nuo receives the redirect locally. |
| `github-copilot` | Device code (RFC 8628) | A URL plus a short code; enter it on any device signed into GitHub. |
| `antigravity` | Browser PKCE | Browser opens Google OAuth; Nuo receives the redirect locally. |
| `xai` | Browser PKCE | Loopback callback binds `127.0.0.1:56121`. |

Pasting an API key on any of these downgrades the connection to the static-key (BYOK) lane (`[INV-LANE-01]`).

Configuration itself is declarative. Provider **connections** persist in `connections.toml` under the server state directory (`$XDG_STATE_HOME/nuo-server/connections.toml`), while server behavior settings live in `server.toml`, `client.toml` and `agent.toml` under `$XDG_CONFIG_HOME/nuo-server/`. Client presentation preferences (`terminal.toml`) live independently under `$XDG_CONFIG_HOME/nuo-cli/`. Credentials never enter config files: OAuth token sets live in `auth.toml` and API keys in `credentials.toml`, both under `$XDG_STATE_HOME/nuo-server/` with mode `0600` (`[INV-AUTH-02]`). The Connections surface (palette → Connections, or `a` in the model picker) authors the connection entry for you.

---

## 3. Verify

Confirm the connection is discoverable and reports the expected models:

```bash
nuo status
```

The provider should appear with a live connection. You can also switch the active model with the `/models` command.

---

## Related

- [Manage Threads and Sessions](manage-threads.md)
- [Inspect Token Usage](inspect-usage.md)
