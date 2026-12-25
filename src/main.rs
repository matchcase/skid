//! skid — a minimal environment manager for AI coding agents.
//! One spec, one pure function, eight commands (arch §6).

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::process::ExitCode;

mod adapters;
mod checkpoint;
mod engine;
mod errors;
mod fetch;
mod spec;
mod status;

#[derive(Parser)]
#[command(
    name = "skid",
    version,
    about = "A minimal environment manager for AI coding agents"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Show what sync would change without changing anything
    #[arg(long, global = true)]
    dry_run: bool,
    /// Print every action, not just notable ones
    #[arg(long, global = true)]
    verbose: bool,
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scaffold a spec (agents = [claude-code])
    Init,
    /// Add a content unit or service: resolve → record pin → sync
    Add {
        /// e.g. github:acme/skill, git:URL[/subdir], path:~/skills/x, npx:pkg, command:bin, url:…
        spec: String,
        /// Comma-separated agent list (default: [env].agents)
        #[arg(long)]
        agents: Option<String>,
        /// Git ref (tag/branch) to pin instead of HEAD
        #[arg(long)]
        pin: Option<String>,
        /// Content kind when the source shape is ambiguous (skill | subagent | command)
        #[arg(long)]
        kind: Option<String>,
    },
    /// Remove an entry from the spec and sync
    Rm { name: String },
    /// Re-resolve pins: show what changed → record → sync
    Update { names: Vec<String> },
    /// The pure function: converge agent dirs to the spec
    Sync,
    /// Presence + local compare + backups; no network unless --verify-services
    Status {
        /// Check that pinned npx: versions still resolve (opt-in: uses the network; uvx: skipped)
        #[arg(long)]
        verify_services: bool,
    },
    /// Restore the previous spec generation and re-sync (undo the last state change)
    Undo,
    /// List spec checkpoints (newest first)
    Generations,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            if cli.json {
                println!("{}", serde_json::json!({ "error": format!("{e:#}") }));
            } else {
                eprintln!("skid: {e:#}");
            }
            ExitCode::from(1)
        }
    }
}

fn run(cli: &Cli) -> Result<u8> {
    let p = engine::EnvPaths::from_env()?;
    let mode = if cli.dry_run {
        engine::SyncMode::Plan
    } else {
        engine::SyncMode::Execute
    };
    let mut code = 0u8;
    match &cli.cmd {
        Cmd::Init => {
            if mode.is_plan() {
                eprintln!("dry run: would write spec at {}", p.spec.display());
                if cli.json {
                    println!(
                        "{}",
                        serde_json::json!({ "plan": format!("would write {}", p.spec.display()) })
                    );
                }
            } else {
                engine::init(&p)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::json!({ "wrote": p.spec.display().to_string() })
                    );
                }
            }
        }
        Cmd::Add {
            spec: s,
            agents,
            pin,
            kind,
        } => {
            let r = engine::add(
                &p,
                s,
                agents.as_deref(),
                pin.as_deref(),
                kind.as_deref(),
                mode,
            )?;
            r.print(cli.verbose, cli.json);
        }
        Cmd::Rm { name } => {
            let r = engine::rm(&p, name, mode)?;
            r.print(cli.verbose, cli.json);
        }
        Cmd::Update { names } => {
            if !p.spec.exists() {
                return Err(errors::SkidError::NoSpec(p.spec.clone()).into());
            }
            let r = engine::update(&p, names, mode)?;
            r.print(cli.verbose, cli.json);
        }
        Cmd::Sync => {
            if !p.spec.exists() {
                return Err(errors::SkidError::NoSpec(p.spec.clone()).into());
            }
            let spec = crate::spec::load(&p.spec)?;
            let r = engine::sync(&spec, &p, mode)?;
            r.print(cli.verbose, cli.json);
        }
        Cmd::Status { verify_services } => {
            let (rows, dirty) = status::status(&p, *verify_services)?;
            status::print_rows(&rows, cli.json);
            if dirty {
                code = 3;
            }
        }
        Cmd::Undo => {
            match checkpoint::undo(&p.home, &p.spec, mode)? {
                Some((seq, spec)) => {
                    if mode.is_plan() {
                        // undo already printed its dry-run line
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::json!({ "plan": format!("would restore generation {seq}") })
                            );
                        }
                    } else {
                        // progress is a diagnostic: keep stdout valid JSON
                        eprintln!("restored generation {seq}; re-syncing");
                        let r = engine::sync(&spec, &p, mode)?;
                        if cli.json {
                            let actions = serde_json::json!({
                                "restored_generation": seq,
                                "actions": r.actions,
                            });
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&actions).unwrap_or_default()
                            );
                        } else {
                            r.print(cli.verbose, cli.json);
                        }
                    }
                }
                None => {
                    if mode.is_plan() {
                        // undo already reported the dry-run outcome
                    } else if cli.json {
                        println!(
                            "{}",
                            serde_json::json!({ "restored_generation": serde_json::Value::Null })
                        );
                    } else {
                        println!("nothing to undo");
                    }
                }
            }
            let _ = code;
        }
        Cmd::Generations => {
            let gens = checkpoint::list(&p.home)?;
            let head = checkpoint::head(&p.home)?.unwrap_or(0);
            if cli.json {
                let rows: Vec<serde_json::Value> = gens
                    .iter()
                    .map(|(s, t)| serde_json::json!({ "seq": s, "mtime": t, "head": *s == head }))
                    .collect();
                println!("{}", serde_json::json!({ "generations": rows }));
            } else if gens.is_empty() {
                println!("no checkpoints");
            } else {
                let header = format!("{:<6} {}", "GEN", "TIME");
                println!("{header}");
                for (seq, mtime) in gens {
                    let marker = if seq == head { " (head)" } else { "" };
                    println!("{seq:<6} {mtime}s{marker}");
                }
            }
        }
    }
    Ok(code)
}
