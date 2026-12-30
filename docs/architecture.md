# Harness v2 Architecture (Rust)

Harness v2 is built around **personal sovereignty**, **offline local-model readiness**, and **portability across macOS, NixOS, and Docker**.

## Design Principles

1. **Daemon-first separation**: One auditable Rust engine (`harness-core` + `harness-cli`) powers CLI runs, headless Docker deployments, an embedded browser Web-UI, and future lightweight desktop wrappers (Tauri 2 for macOS + NixOS, or an optional thin SwiftUI macOS client).
2. **Zero external runtime dependencies**: TLS via `rustls` and persistence via bundled `rusqlite` (SQLite + FTS5) mean one self-contained binary with no OpenSSL, Node.js, or Electron ABI breakage.
3. **Local-model ergonomics from day one**:
   - Deterministic `BTreeMap` tool ordering and sorted soul rendering keep prompt prefixes byte-stable for both local KV-cache reuse (`llama.cpp`, `mlx-lm`) and Anthropic prompt caching.
   - Native parsing of both structured `reasoning_content` deltas and inline `<think>...</think>` streams.
   - Turn-atomic context compaction (`engine/context.rs`) drops oldest middle turns without ever orphaning `tool_result` blocks, and truncates huge tool outputs preserving head + tail.
4. **Process-isolated extensibility**:
   - **MCP (`stdio`)** replaces in-process plugin code loading for external integrations (IBKR, calendar, databases, custom scripts).
   - **Agent Skills (`SKILL.md`)** follow the open `agentskills.io` convention with progressive disclosure via `load_skill`.
   - **Typed `ToolHook` / `PromptHook`** in `EventBus` support `Allow`, `Block`, and `Override` (short-circuiting host execution so sandbox interceptors never double-execute on the host).

## Security Boundaries

| Layer | Protection |
| :--- | :--- |
| Filesystem | `WorkspaceGuard` resolves symlinks via `canonicalize()` (including deepest existing ancestor for new writes) and enforces deny-first glob rules (`.env`, `*.key`, `*.pem`). |
| Shell | Runs inside validated workspace directory with `env_clear()` by default (no API key leakage) and `kill_on_drop(true)`. |
| Network (`http_fetch`) | DNS + IP check blocks `localhost`, `.local`, RFC1918, CGNAT, loopback, unique-local IPv6, and link-local / cloud metadata (`169.254.169.254`) unless explicitly enabled. |
| Daemon (`harness daemon`) | Binds to `127.0.0.1` by default, requires constant-time Bearer token auth on `/api/*` and `/ws`, enforces `DefaultBodyLimit`, sends strict CSP headers, and isolates conversation history + `CancellationToken` per connection. |

## Roadmap

- **Milestone 1 (Complete):** `harness-core`, `harness-cli`, OpenAI-compat + Anthropic providers, `WorkspaceGuard`, `SKILL.md`, stdio MCP client, SQLite FTS5 memory, secure `harness daemon` + embedded Web-UI, `flake.nix`, `Dockerfile`, CI.
- **Milestone 2:** Out-of-process sandbox `ToolHook` (`bubblewrap` on NixOS/Linux, Docker/Podman, macOS `sandbox-exec`), Streamable HTTP MCP transport, JSON-over-stdio user hooks, OpenTelemetry GenAI exporter.
- **Milestone 3:** Thin desktop wrapper (Tauri 2 for macOS + NixOS, or native SwiftUI macOS menubar client talking to `harnessd`), optional local vector embeddings (`sqlite-vec`).
