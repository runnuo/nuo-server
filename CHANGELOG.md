# Changelog

All notable changes to `nuo-server` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Standalone headless `nuo-server` binary decoupled from the terminal client
  (`nuo-cli`).
- Provider Plugin architecture: every provider surface is a declarative
  `provider.toml` plus an optional sandboxed Core WASM module, installed through
  the server's public control plane.
- Declarative Role Plugin packages (pure data; no embedded code)
  (Provider WASM sandbox in `nuo-plugin-host::wasm`).
- Documented Wire Protocol contract (`docs/reference/wire-protocol.md`) and the
  contract test suite that pins it.
- Deployment manifests under `deploy/`.
- `/healthz` and `/readyz` probes, graceful drain, and rolling backup support.

### Changed

- The server ships no built-in provider table; each first-party plugin has its own repository and version.
