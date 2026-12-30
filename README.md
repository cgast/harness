# Harness

**Personal, sovereign, local-first LLM agent runtime in Rust.**

One small, auditable binary with zero runtime dependencies (uses `rustls` + bundled SQLite) that runs identically on **macOS**, **NixOS**, and **Docker** — ready for cloud models today and 100% offline local models (`llama-server`, `mlx-lm`, Ollama, vLLM) tomorrow.

Successor to [`cgast/harness-ts`](https://github.com/cgast/harness-ts).

---

## Core Design

- **Single portable binary (`harness`)**: CLI, interactive terminal chat, and local HTTP/WebSocket daemon with an embedded Web-UI — no Node.js, no Electron, no `node_modules`.
- **Local-first by default**: Profile-based config (`ollama`, `local`, `anthropic`, `openai`). Switching from cloud to a local inference engine is a one-line profile change. Handles both `reasoning_content` and inline `<think>...</think>` blocks from local reasoning models, plus prefix-stable context compaction for smaller local context windows.
- **Open standards (2026)**:
  - **MCP (Model Context Protocol)** over `stdio` — attach external tools as process-isolated local servers in any language.
  - **Agent Skills (`SKILL.md`)** — standard YAML-frontmatter Markdown skills with on-demand progressive disclosure (`load_skill`).
  - **Souls (`souls/*.yaml`)** — version-controlled personality, ethics, and boundaries.
- **Offline SQLite + FTS5 memory**: Sessions, event logs, and full-text searchable personal memory live in one local SQLite file you own (`~/.harness/data/harness.db`).
- **Secure by default**:
  - Symlink-safe `WorkspaceGuard` using `canonicalize()` (blocks `..`, symlink escapes, `.env`, `*.key`, `*.pem`).
  - Clean environment isolation in `shell` (host API keys are not leaked to child processes).
  - SSRF protection in `http_fetch` (blocks `localhost`, RFC1918, link-local, and `169.254.169.254` metadata IPs).
  - Daemon binds strictly to `127.0.0.1` with constant-time Bearer token authentication, bounded request bodies, and isolated per-connection state.

---

## Quick Start

### Install prebuilt binary (macOS / Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/cgast/harness/main/scripts/install.sh | sh
```

Or download an archive directly from [GitHub Releases](https://github.com/cgast/harness/releases) (macOS Apple Silicon & Intel, Linux x86_64 GNU & static `musl`, Linux ARM64, Windows x86_64 — all with `SHA256SUMS.txt`).

### Build from source (macOS / Linux / NixOS)

```bash
# Cargo
cargo build --release
./target/release/harness --help

# Or with Nix (native on NixOS & macOS, no FHS hack)
nix run . -- --help
nix build
```

### Pull Docker package (GHCR)

```bash
docker pull ghcr.io/cgast/harness:latest
```

### Cutting a release

Push a semver tag (or trigger **Actions → Release** manually) to build all cross-platform binaries, push the multi-arch `ghcr.io/cgast/harness` image, and publish a GitHub Release:

```bash
git tag v0.2.0 && git push origin v0.2.0
```

### Initialize local-first config

```bash
harness init
# Creates ~/.harness/config.yaml with ollama, local, anthropic, and openai profiles
```

### Run tasks

```bash
# Single-shot task (uses auto profile: ANTHROPIC_API_KEY -> OPENAI_API_KEY -> local Ollama)
harness "Summarize the Rust files in this workspace"

# Explicitly target a local model (Ollama or llama-server / mlx-lm)
harness --profile ollama --model qwen3:14b "List files and inspect Cargo.toml"
harness --profile local --verbose "Explain the architecture"

# Interactive multi-turn chat
harness chat
```

### Start the local daemon + embedded Web-UI

```bash
harness daemon
# Prints:
#   Web-UI: http://127.0.0.1:3737/
#   Token:  hrn_...
#   Tip:    open http://127.0.0.1:3737/#token=hrn_...
```

### Docker

```bash
cp .env.example .env
# Edit .env and set HARNESS_AUTH_TOKEN (and optional API keys)
docker compose up --build
```

---

## Architecture

```
harness/
├── crates/
│   ├── harness-core/     # Pure library: agent loop, providers, tools, MCP, SKILL.md, SQLite, WorkspaceGuard
│   └── harness-cli/      # Single `harness` binary: CLI, chat REPL, secure axum daemon + embedded Web-UI
├── souls/                # Soul documents (default, professional, witty)
├── skills/               # Open Agent Skills (skills/<name>/SKILL.md)
├── docs/architecture.md  # Detailed v2 architecture & roadmap
├── flake.nix             # Reproducible NixOS & macOS builds
├── Dockerfile            # Multi-stage Rust -> distroless non-root image
└── docker-compose.yml    # Hardened local deployment
```

See [`docs/architecture.md`](docs/architecture.md) for the full design rationale, hook system, MCP configuration, and macOS/Tauri/SwiftUI desktop roadmap.
