//! `agentscope mcp`: the factory as an MCP server over stdio, so the agent
//! in a loop can read its item and the repo's lessons, and any agent can
//! look at or add to the queue. Review decisions are left out on purpose:
//! the review gate belongs to people (docs/FACTORY.md section 7).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use agentscope_factory::runner::{ITEM_ENV, REPO_ENV};
use agentscope_factory::service::AddRequest;
use agentscope_factory::ItemKind;
use serde_json::{json, Value};

use crate::backend::{repo_root, Backend};

const PROTOCOL_VERSION: &str = "2025-06-18";

fn tools() -> Value {
    json!([
        {
            "name": "factory_current_item",
            "description": "The factory item this loop is working on, with its acceptance criteria and history (why earlier tries failed, what reviewers asked). Only inside a factory loop.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "factory_list_items",
            "description": "Items in the factory queue of this repo, in queue order.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "state": { "type": "string", "description": "Only these states, comma-separated: queued, claimed, context, acting, verifying, in_review, merging, shipped, needs_you, closed." }
                }
            }
        },
        {
            "name": "factory_get_item",
            "description": "One factory item with its history.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "factory_add_item",
            "description": "Add work to this repo's factory queue, such as a follow-up found while working. It waits for a loop like any other item.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "kind": { "type": "string", "enum": ["bug", "feature", "ask", "task"] },
                    "acceptance": { "type": "array", "items": { "type": "string" } },
                    "labels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title"]
            }
        },
        {
            "name": "factory_lessons",
            "description": "Lessons from earlier reviews in this repo (the company brain). Follow them.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

fn repo() -> PathBuf {
    match std::env::var_os(REPO_ENV).filter(|v| !v.is_empty()) {
        Some(r) => PathBuf::from(r),
        None => repo_root(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
    }
}

fn call_tool(backend: &Backend, name: &str, args: &Value) -> Result<Value, String> {
    let repo = repo();
    match name {
        "factory_current_item" => {
            let id = std::env::var(ITEM_ENV)
                .map_err(|_| "this agent is not running in a factory loop".to_string())?;
            backend.get(&id)
        }
        "factory_list_items" => backend.list(Some(&repo), args["state"].as_str()),
        "factory_get_item" => backend.get(args["id"].as_str().ok_or("id is required")?),
        "factory_add_item" => {
            let strings = |k: &str| -> Vec<String> {
                args[k]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            backend.add(AddRequest {
                repo: repo.to_string_lossy().into_owned(),
                title: args["title"].as_str().ok_or("title is required")?.into(),
                body: args["body"].as_str().unwrap_or("").into(),
                kind: args["kind"].as_str().and_then(ItemKind::parse),
                acceptance: strings("acceptance"),
                labels: strings("labels"),
                link: None,
            })
        }
        "factory_lessons" => backend.lessons(&repo),
        _ => Err(format!("unknown tool {name}")),
    }
}

/// Answers one JSON-RPC message; `None` for notifications.
pub fn handle(backend: &Backend, msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "agentscope-factory", "version": env!("CARGO_PKG_VERSION") },
            "instructions": "Tools for the AgentScope software factory: read the item you are working on and the repo's lessons, and queue follow-up work."
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            Ok(match call_tool(backend, name, &args) {
                Ok(v) => json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }],
                    "isError": false
                }),
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            })
        }
        _ => Err(json!({ "code": -32601, "message": format!("method not found: {method}") })),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
    })
}

pub fn serve(data_dir: &Path) -> Result<(), String> {
    let backend = Backend::connect(data_dir, false)?;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&backend, &msg),
            Err(e) => Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": e.to_string() }
            })),
        };
        if let Some(r) = reply {
            writeln!(stdout, "{r}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
