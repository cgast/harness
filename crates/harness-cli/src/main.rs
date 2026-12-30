mod daemon;

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use harness_core::config::HarnessConfig;
use harness_core::events::AgentEvent;
use harness_core::skills::Skill;
use harness_core::soul::SoulDocument;
use harness_core::{HarnessRuntime, RuntimeOverrides};
use tokio_util::sync::CancellationToken;

#[derive(Parser, Debug)]
#[command(
    name = "harness",
    version,
    about = "Personal, sovereign, local-first LLM agent runtime"
)]
struct Cli {
    /// Path to config.yaml (defaults to $HARNESS_HOME/config.yaml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Model profile from config (e.g. ollama, local, anthropic, openai, auto)
    #[arg(short, long, global = true)]
    profile: Option<String>,

    /// Override model name for the selected profile
    #[arg(short, long, global = true)]
    model: Option<String>,

    /// Soul ID to load from souls/
    #[arg(long, global = true)]
    soul: Option<String>,

    /// Max agent loop iterations
    #[arg(long, global = true)]
    max_iterations: Option<usize>,

    /// Do not persist sessions/memory to disk (use in-memory SQLite)
    #[arg(long, global = true)]
    ephemeral: bool,

    /// Print thinking/reasoning tokens and tool details
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Option<Commands>,

    /// Shorthand task prompt when no subcommand is given
    #[arg(trailing_var_arg = true)]
    task: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run a single task and exit
    Run {
        #[arg(required = true)]
        task: Vec<String>,
    },
    /// Start an interactive multi-turn terminal chat session
    Chat,
    /// Start the secure local HTTP/WebSocket daemon with embedded Web-UI
    Daemon {
        /// Override bind address (default: 127.0.0.1)
        #[arg(long)]
        bind: Option<String>,
        /// Override port (default: 3737)
        #[arg(long)]
        port: Option<u16>,
    },
    /// List discovered Agent Skills (SKILL.md)
    Skills,
    /// List available Souls
    Souls,
    /// Show recent saved sessions
    Sessions {
        #[arg(long, default_value_t = 15)]
        limit: usize,
    },
    /// Write a starter local-first config.yaml to $HARNESS_HOME/config.yaml
    Init {
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    if let Err(err) = run_cli().await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn run_cli() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let cfg = HarnessConfig::load(cli.config.as_deref())?;

    let overrides = RuntimeOverrides {
        profile: cli.profile.clone(),
        model: cli.model.clone(),
        soul: cli.soul.clone(),
        max_iterations: cli.max_iterations,
        ephemeral: cli.ephemeral,
    };

    match cli.command {
        Some(Commands::Init { force }) => {
            init_config(&cfg, force)?;
        }
        Some(Commands::Skills) => {
            let skills = Skill::discover(&cfg.skill_dirs());
            if skills.is_empty() {
                println!("No SKILL.md files found.");
            } else {
                for s in skills {
                    println!(
                        "- {} — {} ({})",
                        s.name,
                        s.description,
                        s.root_dir.display()
                    );
                }
            }
        }
        Some(Commands::Souls) => {
            let souls = SoulDocument::list_all(&cfg.soul_dirs());
            if souls.is_empty() {
                println!("No souls found.");
            } else {
                for s in souls {
                    println!("- {} ({})", s.id, s.name);
                }
            }
        }
        Some(Commands::Sessions { limit }) => {
            let db_path = cfg.harness_home.join("data").join("harness.db");
            if !db_path.exists() {
                println!("No sessions recorded yet.");
                return Ok(());
            }
            let store = harness_core::persistence::SqliteStore::open(&db_path)?;
            let sessions = store.list_sessions(limit)?;
            for s in sessions {
                println!(
                    "{} | {} ({}) | {}",
                    &s.id[..8.min(s.id.len())],
                    s.profile,
                    s.model,
                    s.task.chars().take(72).collect::<String>()
                );
            }
        }
        Some(Commands::Daemon { bind, port }) => {
            let mut cfg = cfg;
            if let Some(b) = bind {
                cfg.daemon.bind = b;
            }
            if let Some(p) = port {
                cfg.daemon.port = p;
            }
            let runtime = Arc::new(HarnessRuntime::init(cfg, overrides).await?);
            daemon::serve(runtime).await?;
        }
        Some(Commands::Chat) => {
            let runtime = HarnessRuntime::init(cfg, overrides).await?;
            run_chat(&runtime, cli.verbose).await?;
        }
        Some(Commands::Run { task }) => {
            let prompt = task.join(" ");
            let runtime = HarnessRuntime::init(cfg, overrides).await?;
            run_single_task(&runtime, &prompt, cli.verbose).await?;
        }
        None => {
            if !cli.task.is_empty() {
                let prompt = cli.task.join(" ");
                let runtime = HarnessRuntime::init(cfg, overrides).await?;
                run_single_task(&runtime, &prompt, cli.verbose).await?;
            } else {
                let runtime = HarnessRuntime::init(cfg, overrides).await?;
                run_chat(&runtime, cli.verbose).await?;
            }
        }
    }

    Ok(())
}

async fn run_single_task(
    runtime: &HarnessRuntime,
    task: &str,
    verbose: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let cancel = CancellationToken::new();
    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_sig.cancel();
        }
    });

    let mut rx = runtime.bus.subscribe();
    let printer = tokio::spawn(async move {
        let mut stdout = io::stdout();
        let mut in_thinking = false;
        while let Ok(ev) = rx.recv().await {
            match ev {
                AgentEvent::ThinkingDelta { text, .. } if verbose => {
                    if !in_thinking {
                        let _ = write!(stdout, "\x1b[2m[thinking] ");
                        in_thinking = true;
                    }
                    let _ = write!(stdout, "{text}");
                    let _ = stdout.flush();
                }
                AgentEvent::LlmDelta { text, .. } => {
                    if in_thinking {
                        let _ = writeln!(stdout, "\x1b[0m");
                        in_thinking = false;
                    }
                    let _ = write!(stdout, "{text}");
                    let _ = stdout.flush();
                }
                AgentEvent::ToolStart { name, args, .. } if verbose => {
                    if in_thinking {
                        let _ = writeln!(stdout, "\x1b[0m");
                        in_thinking = false;
                    }
                    eprintln!("\x1b[36m[tool:{name}]\x1b[0m {args}");
                }
                AgentEvent::ToolResult {
                    name,
                    success,
                    duration_ms,
                    ..
                } if verbose => {
                    let status = if success { "ok" } else { "err" };
                    eprintln!("\x1b[2m[tool:{name} {status} in {duration_ms}ms]\x1b[0m");
                }
                AgentEvent::ToolBlocked { name, reason, .. } => {
                    eprintln!("\x1b[33m[blocked:{name}]\x1b[0m {reason}");
                }
                AgentEvent::AgentEnd { .. } => {
                    if in_thinking {
                        let _ = write!(stdout, "\x1b[0m");
                    }
                    let _ = writeln!(stdout);
                    let _ = stdout.flush();
                    break;
                }
                _ => {}
            }
        }
    });

    let (result, _) = runtime.run(task, cancel).await?;
    let _ = printer.await;

    if verbose {
        eprintln!(
            "\x1b[2m[done: {} iter, {} in / {} out tokens (cache read: {})]\x1b[0m",
            result.iterations,
            result.usage.input_tokens,
            result.usage.output_tokens,
            result.usage.cache_read_tokens
        );
    }

    Ok(())
}

async fn run_chat(
    runtime: &HarnessRuntime,
    verbose: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "Harness v{} — profile: {} ({}) | tools: {} | type '/exit' to quit",
        env!("CARGO_PKG_VERSION"),
        runtime.profile_name,
        runtime.profile.model,
        runtime.tools.names().len()
    );

    let mut history = Vec::new();
    let stdin = io::stdin();

    loop {
        print!("\n> ");
        io::stdout().flush()?;

        let mut line = String::new();
        let read = stdin.lock().read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches!(trimmed, "/exit" | "/quit") {
            break;
        }
        if trimmed == "/clear" {
            history.clear();
            println!("(conversation cleared)");
            continue;
        }

        let cancel = CancellationToken::new();
        let mut rx = runtime.bus.subscribe();
        let printer = tokio::spawn(async move {
            let mut stdout = io::stdout();
            while let Ok(ev) = rx.recv().await {
                match ev {
                    AgentEvent::LlmDelta { text, .. } => {
                        let _ = write!(stdout, "{text}");
                        let _ = stdout.flush();
                    }
                    AgentEvent::ToolStart { name, .. } if verbose => {
                        eprintln!("\n\x1b[36m[tool:{name}]\x1b[0m");
                    }
                    AgentEvent::AgentEnd { .. } => {
                        let _ = writeln!(stdout);
                        let _ = stdout.flush();
                        break;
                    }
                    _ => {}
                }
            }
        });

        match runtime
            .run_with_history(trimmed, history.clone(), cancel)
            .await
        {
            Ok((_, state)) => {
                let _ = printer.await;
                history = state.messages;
            }
            Err(err) => {
                let _ = printer.await;
                eprintln!("\nerror: {err}");
            }
        }
    }

    Ok(())
}

fn init_config(cfg: &HarnessConfig, force: bool) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(&cfg.harness_home)?;
    let path = cfg.harness_home.join("config.yaml");
    if path.exists() && !force {
        println!(
            "Config already exists at {} (pass --force to overwrite)",
            path.display()
        );
        return Ok(());
    }

    let starter = r#"# Harness v2 — Local-first sovereign agent configuration
# Switch from cloud to local models anytime by changing `defaults.profile`.

defaults:
  profile: auto          # auto | ollama | local | anthropic | openai
  soul: default
  max_iterations: 25
  max_tool_output_chars: 32000
  shell_inherit_env: false
  allow_private_http: false
  parallel_tool_calls: true

profiles:
  # Local Ollama (default offline fallback)
  ollama:
    kind: openai_compat
    base_url: http://127.0.0.1:11434/v1
    model: qwen3:14b
    context_window: 32768
    max_tokens: 4096
    temperature: 0.6

  # Local llama.cpp (llama-server) or Apple Silicon mlx-lm
  local:
    kind: openai_compat
    base_url: http://127.0.0.1:8080/v1
    model: local-model
    context_window: 32768
    max_tokens: 4096
    temperature: 0.6

  # Cloud bridge: Anthropic Claude (supports prompt caching + extended thinking)
  anthropic:
    kind: anthropic
    base_url: https://api.anthropic.com
    model: claude-sonnet-4-5
    api_key: "${ANTHROPIC_API_KEY}"
    context_window: 200000
    max_tokens: 8192
    temperature: 0.7
    prompt_caching: true

  # Cloud bridge: OpenAI
  openai:
    kind: openai_compat
    base_url: https://api.openai.com/v1
    model: gpt-5
    api_key: "${OPENAI_API_KEY}"
    context_window: 200000
    max_tokens: 8192
    temperature: 0.7

workspace:
  allow_outside_workdir: false
  shell_restrict_to_workdir: true
  denied_paths:
    - ".env"
    - ".env.*"
    - "*.pem"
    - "*.key"
    - ".git/config"

daemon:
  bind: 127.0.0.1
  port: 3737
  # Optional: set a fixed token via env var; otherwise an ephemeral token is generated per start.
  # auth_token: "${HARNESS_AUTH_TOKEN}"

# Optional: attach local process-isolated MCP servers (stdio)
mcp_servers: {}
#   filesystem:
#     command: npx
#     args: ["-y", "@modelcontextprotocol/server-filesystem", "."]
#     enabled: true
"#;

    std::fs::write(&path, starter)?;
    println!("Wrote starter config to {}", path.display());
    Ok(())
}
