//! `agentscope`: drive the software factory from a terminal or a script, and
//! serve it to agents over MCP (docs/FACTORY.md section 10).

mod backend;
mod mcp;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agentscope_factory::runner::Progress;
use agentscope_factory::service::{AddRequest, DecisionKind, DecisionRequest};
use agentscope_factory::{ItemId, ItemKind, CONFIG_PATH};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::Value;

use backend::{repo_root, Backend};

pub use agentscope_factory::STARTER_CONFIG;

#[derive(Parser)]
#[command(name = "agentscope", version, about = "AgentScope software factory")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Work with the factory queue and loops.
    Factory {
        /// Print JSON instead of text.
        #[arg(long, global = true)]
        json: bool,
        /// Use the factory store directly, even when the app is running.
        #[arg(long, global = true)]
        local: bool,
        /// The repo (default: the git repo around the current folder).
        #[arg(long, global = true)]
        repo: Option<PathBuf>,
        #[command(subcommand)]
        cmd: FactoryCmd,
    },
    /// Serve the factory to an agent over MCP (stdio).
    Mcp,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Bug,
    Feature,
    Ask,
    Task,
}

#[derive(Clone, Copy, ValueEnum)]
enum Verdict {
    Approve,
    Changes,
    Reject,
}

#[derive(Subcommand)]
enum FactoryCmd {
    /// Write a starter .agentscope/factory.yml into the repo.
    Init {
        /// Replace an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Add an item to the repo's queue.
    Add {
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long, value_enum, default_value_t = Kind::Ask)]
        kind: Kind,
        /// An acceptance criterion (repeat for more).
        #[arg(long = "accept")]
        acceptance: Vec<String>,
        /// A label (repeat for more); priority labels move it up the queue.
        #[arg(long = "label")]
        labels: Vec<String>,
    },
    /// Is the factory paused, and how many items are in each state.
    Status,
    /// List items, in queue order.
    List {
        /// Only these states, comma-separated (queued,needs_you,...).
        #[arg(long)]
        state: Option<String>,
        /// Every repo, not only this one.
        #[arg(long)]
        all: bool,
    },
    /// An item with its history.
    Show { id: String },
    /// Run one loop: the given item, or the next queued item of the repo.
    /// In the app it runs in the background; otherwise here, until it ends.
    Run {
        id: Option<String>,
        /// Run here even when the app is running.
        #[arg(long)]
        headless: bool,
    },
    /// Answer the review gate for an item that is in review.
    Decide {
        id: String,
        #[arg(value_enum)]
        verdict: Verdict,
        #[arg(long)]
        note: Option<String>,
        /// With reject: back to the queue instead of closed.
        #[arg(long)]
        requeue: bool,
    },
    /// Send a needs_you item back to the queue.
    Requeue { id: String },
    /// Close an item.
    Close {
        id: String,
        #[arg(long, default_value = "closed by you")]
        reason: String,
    },
    /// Stop starting new loops (running loops finish). Needs the app.
    Pause,
    /// Start loops again. Needs the app.
    Resume,
    /// Follow every loop live. Needs the app.
    Watch,
    /// The lessons loops get from the company brain.
    Lessons,
    /// Read GitHub issues and Jira now (the app also polls every
    /// queue.poll_minutes). Without the app: GITHUB_TOKEN or gh, and
    /// JIRA_EMAIL with JIRA_API_TOKEN.
    Sync,
}

fn data_dir() -> Result<PathBuf, String> {
    agentscope_protocol::data_dir().ok_or_else(|| "no data directory on this system".to_string())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Mcp => data_dir().and_then(|d| mcp::serve(&d)),
        Cmd::Factory {
            json,
            local,
            repo,
            cmd,
        } => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let repo = repo.unwrap_or_else(|| repo_root(&cwd));
            factory(cmd, &repo, json, local)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("agentscope: {e}");
            ExitCode::FAILURE
        }
    }
}

fn factory(cmd: FactoryCmd, repo: &Path, json: bool, local: bool) -> Result<(), String> {
    if let FactoryCmd::Init { force } = cmd {
        return init(repo, force);
    }
    let headless = matches!(cmd, FactoryCmd::Run { headless: true, .. });
    let backend = Backend::connect(&data_dir()?, local || headless)?;
    let out = |v: Value, text: &dyn Fn(&Value) -> String| {
        if json {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        } else {
            println!("{}", text(&v));
        }
    };
    match cmd {
        FactoryCmd::Init { .. } => unreachable!(),
        FactoryCmd::Add {
            title,
            body,
            kind,
            acceptance,
            labels,
        } => {
            let v = backend.add(AddRequest {
                repo: repo.to_string_lossy().into_owned(),
                title,
                body,
                kind: Some(match kind {
                    Kind::Bug => ItemKind::Bug,
                    Kind::Feature => ItemKind::Feature,
                    Kind::Ask => ItemKind::Ask,
                    Kind::Task => ItemKind::Task,
                }),
                acceptance,
                labels,
                link: None,
            })?;
            out(v, &|v| {
                format!(
                    "Queued {}: {}",
                    v["id"].as_str().unwrap_or(""),
                    v["title"].as_str().unwrap_or("")
                )
            });
        }
        FactoryCmd::Status => {
            let v = backend.status()?;
            out(v, &|v| {
                let mut s = String::from(if v["paused"].as_bool() == Some(true) {
                    "Paused"
                } else {
                    "Running"
                });
                if !backend.is_app() {
                    s.push_str(" (the app is not running)");
                }
                if let Some(c) = v["counts"].as_object() {
                    for (k, n) in c {
                        s.push_str(&format!("\n  {k:<10} {n}"));
                    }
                }
                s
            });
        }
        FactoryCmd::List { state, all } => {
            let v = backend.list((!all).then_some(repo), state.as_deref())?;
            out(v, &|v| items_table(v));
        }
        FactoryCmd::Show { id } => {
            let v = backend.get(&id)?;
            out(v, &|v| show(v));
        }
        FactoryCmd::Run { id, .. } => {
            let mut on = |p: &Progress| {
                if !json {
                    print_progress(p);
                }
            };
            let v = backend.run(id.as_deref(), Some(repo), &mut on)?;
            if backend.is_app() {
                out(v, &|v| {
                    format!(
                        "Started {} in the app. Follow it with `agentscope factory watch`.",
                        v["id"].as_str().unwrap_or("")
                    )
                });
            } else {
                out(v, &|v| {
                    format!(
                        "{} is {}.",
                        v["id"].as_str().unwrap_or(""),
                        v["state"].as_str().unwrap_or("")
                    )
                });
            }
        }
        FactoryCmd::Decide {
            id,
            verdict,
            note,
            requeue,
        } => {
            let v = backend.decide(DecisionRequest {
                item: ItemId(id),
                decision: match verdict {
                    Verdict::Approve => DecisionKind::Approve,
                    Verdict::Changes => DecisionKind::Changes,
                    Verdict::Reject => DecisionKind::Reject,
                },
                note,
                by: None,
                requeue,
            })?;
            out(v, &|v| {
                format!(
                    "{} is {}.",
                    v["id"].as_str().unwrap_or(""),
                    v["state"].as_str().unwrap_or("")
                )
            });
        }
        FactoryCmd::Requeue { id } => {
            let v = backend.requeue(&id)?;
            out(v, &|v| {
                format!("{} is queued again.", v["id"].as_str().unwrap_or(""))
            });
        }
        FactoryCmd::Close { id, reason } => {
            let v = backend.close(&id, &reason)?;
            out(v, &|v| {
                format!("{} is closed.", v["id"].as_str().unwrap_or(""))
            });
        }
        FactoryCmd::Pause | FactoryCmd::Resume => {
            let v = backend.set_paused(matches!(cmd, FactoryCmd::Pause))?;
            out(v, &|v| {
                if v["paused"].as_bool() == Some(true) {
                    "Paused: no new loops start; running loops finish.".into()
                } else {
                    "Running.".into()
                }
            });
        }
        FactoryCmd::Watch => match &backend {
            Backend::App(c) => c.watch(|event, data| {
                if json {
                    println!("{{\"event\":\"{event}\",\"data\":{data}}}");
                } else if let Ok(p) = serde_json::from_str::<Value>(data) {
                    println!("{}", progress_line(&p));
                }
            })?,
            Backend::Local(_) => return Err("watch needs the AgentScope app running".into()),
        },
        FactoryCmd::Sync => {
            let v = backend.sync(repo)?;
            out(v, &|v| {
                let list = v["sources"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return "This repo only takes work from the app (queue.sources).".into();
                }
                list.iter()
                    .map(|s| {
                        let name = s["name"].as_str().unwrap_or("");
                        match s["error"].as_str() {
                            Some(e) => format!("{name}: failed: {e}"),
                            None => format!(
                                "{name}: {} new, {} updated, {} closed",
                                s["added"], s["updated"], s["closed"]
                            ),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        FactoryCmd::Lessons => {
            let v = backend.lessons(repo)?;
            out(v, &|v| {
                let list = v.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return "No lessons yet.".into();
                }
                list.iter()
                    .map(|l| {
                        format!(
                            "- {} ({})",
                            l["text"].as_str().unwrap_or("").replace('\n', " "),
                            l["file"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
    }
    Ok(())
}

fn init(repo: &Path, force: bool) -> Result<(), String> {
    let path = repo.join(CONFIG_PATH);
    if path.exists() && !force {
        return Err(format!(
            "{} already exists (use --force to replace it)",
            path.display()
        ));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, STARTER_CONFIG).map_err(|e| e.to_string())?;
    println!(
        "Wrote {}. Set verify.commands to your test commands, then add work with `agentscope factory add`.",
        path.display()
    );
    Ok(())
}

fn items_table(v: &Value) -> String {
    let items = v.as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return "No items.".into();
    }
    let mut s = format!("{:<20}  {:<10}  {:>5}  TITLE", "ID", "STATE", "TRIES");
    for i in items {
        s.push_str(&format!(
            "\n{:<20}  {:<10}  {:>5}  {}",
            i["id"].as_str().unwrap_or(""),
            i["state"].as_str().unwrap_or(""),
            i["tries"],
            i["title"].as_str().unwrap_or("")
        ));
    }
    s
}

fn show(v: &Value) -> String {
    let i = &v["item"];
    let mut s = format!(
        "{}  {}\n{} ({}), {} tries, from {} {}",
        i["id"].as_str().unwrap_or(""),
        i["title"].as_str().unwrap_or(""),
        i["state"].as_str().unwrap_or(""),
        i["kind"].as_str().unwrap_or(""),
        i["tries"],
        i["source"].as_str().unwrap_or(""),
        i["source_ref"].as_str().unwrap_or(""),
    );
    if let Some(wt) = v["worktree"].as_str() {
        s.push_str(&format!("\nWorktree: {wt}"));
    }
    if let Some(h) = v["history"].as_array() {
        s.push_str("\nHistory:");
        for e in h {
            let mut line = format!(
                "\n  {}  {} -> {}  ({})",
                e["at"].as_str().unwrap_or("").get(..19).unwrap_or(""),
                e["from"].as_str().unwrap_or(""),
                e["to"].as_str().unwrap_or(""),
                e["event"]["event"].as_str().unwrap_or("")
            );
            for key in ["reason", "note"] {
                if let Some(t) = e["event"][key].as_str() {
                    line.push_str(&format!(": {}", first_line(t)));
                }
            }
            s.push_str(&line);
        }
    }
    s
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn print_progress(p: &Progress) {
    if let Ok(v) = serde_json::to_value(p) {
        println!("{}", progress_line(&v));
    }
}

/// One line per progress step, for `run` and `watch`.
fn progress_line(v: &Value) -> String {
    match v["type"].as_str() {
        Some("item") => format!(
            "[{}] {} ({} tries)",
            v["item"]["state"].as_str().unwrap_or(""),
            v["item"]["title"].as_str().unwrap_or(""),
            v["item"]["tries"]
        ),
        Some("loop") => {
            let ev = &v["event"];
            match ev["kind"].as_str() {
                Some("tool") => format!(
                    "  {} {}",
                    ev["name"].as_str().unwrap_or(""),
                    first_line(ev["detail"].as_str().unwrap_or(""))
                ),
                Some("message") => format!("  > {}", first_line(ev["text"].as_str().unwrap_or(""))),
                Some(k) => format!("  ({k})"),
                None => String::new(),
            }
        }
        Some("try") => {
            let r = &v["report"];
            if r["passed"].as_bool() == Some(true) {
                format!(
                    "Try {} passed (${:.2}).",
                    v["number"],
                    r["cost_usd"].as_f64().unwrap_or(0.0)
                )
            } else {
                let reason = r["reason"].as_str().unwrap_or("");
                let mut s = format!("Try {} failed: {}", v["number"], first_line(reason));
                let rest: Vec<&str> = reason.lines().skip(1).collect();
                for line in &rest[rest.len().saturating_sub(8)..] {
                    s.push_str(&format!("\n    {line}"));
                }
                s
            }
        }
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn starter_config_is_valid() {
        agentscope_factory::FactoryConfig::parse(super::STARTER_CONFIG).unwrap();
    }

    #[test]
    fn cli_parses() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }
}
