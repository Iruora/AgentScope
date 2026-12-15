//! What a harness reports while it works, from its JSON output on stdout.
//!
//! Claude Code: `--output-format stream-json` (one JSON object per line:
//! `system`, `assistant`, `user`, `result`). Codex: `exec --json` (JSON
//! Lines: `thread.started`, `turn.*`, `item.*`, `error`). Unknown lines are
//! ignored, so a harness adding fields or types never breaks a loop.

use serde::Serialize;
use serde_json::Value;

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LoopEvent {
    Started {
        session_id: String,
    },
    /// A tool call or command. `detail` is the command line for shells.
    Tool {
        name: String,
        detail: String,
    },
    /// Text the agent wrote to the user.
    Message {
        text: String,
    },
    Usage {
        #[cfg_attr(feature = "specta", specta(type = f64))]
        input_tokens: u64,
        #[cfg_attr(feature = "specta", specta(type = f64))]
        output_tokens: u64,
        #[cfg_attr(feature = "specta", specta(type = f64))]
        cached_tokens: u64,
        cost_usd: Option<f64>,
    },
    /// The harness ended its turn. `ok` is false when it reported an error.
    Finished {
        ok: bool,
        error: Option<String>,
    },
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn tool_detail(name: &str, input: &Value) -> String {
    match name {
        "Bash" => s(&input["command"]),
        _ => ["file_path", "path", "pattern", "url"]
            .iter()
            .map(|k| s(&input[*k]))
            .find(|v| !v.is_empty())
            .unwrap_or_default(),
    }
}

pub fn parse_claude_line(line: &str) -> Vec<LoopEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match v["type"].as_str() {
        Some("system") if v["subtype"] == "init" => vec![LoopEvent::Started {
            session_id: s(&v["session_id"]),
        }],
        Some("assistant") => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| match c["type"].as_str() {
                Some("tool_use") => {
                    let name = s(&c["name"]);
                    Some(LoopEvent::Tool {
                        detail: tool_detail(&name, &c["input"]),
                        name,
                    })
                }
                Some("text") => Some(LoopEvent::Message {
                    text: s(&c["text"]),
                }),
                _ => None,
            })
            .collect(),
        Some("result") => {
            let u = &v["usage"];
            let ok = v["subtype"] == "success" && !v["is_error"].as_bool().unwrap_or(false);
            vec![
                LoopEvent::Usage {
                    input_tokens: n(&u["input_tokens"]) + n(&u["cache_creation_input_tokens"]),
                    output_tokens: n(&u["output_tokens"]),
                    cached_tokens: n(&u["cache_read_input_tokens"]),
                    cost_usd: v["total_cost_usd"].as_f64(),
                },
                LoopEvent::Finished {
                    ok,
                    error: (!ok).then(|| s(&v["subtype"])),
                },
            ]
        }
        _ => Vec::new(),
    }
}

pub fn parse_codex_line(line: &str) -> Vec<LoopEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let item = &v["item"];
    match v["type"].as_str() {
        Some("thread.started") => vec![LoopEvent::Started {
            session_id: s(&v["thread_id"]),
        }],
        Some("item.started") if item["type"] == "command_execution" => {
            vec![LoopEvent::Tool {
                name: "shell".into(),
                detail: s(&item["command"]),
            }]
        }
        Some("item.completed") => match item["type"].as_str() {
            Some("agent_message") => vec![LoopEvent::Message {
                text: s(&item["text"]),
            }],
            Some("file_change") => {
                let paths: Vec<String> = item["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| s(&c["path"]))
                    .filter(|p| !p.is_empty())
                    .collect();
                vec![LoopEvent::Tool {
                    name: "file_change".into(),
                    detail: paths.join(" "),
                }]
            }
            Some("mcp_tool_call") => vec![LoopEvent::Tool {
                name: s(&item["tool"]),
                detail: s(&item["server"]),
            }],
            _ => Vec::new(),
        },
        Some("turn.completed") => {
            let u = &v["usage"];
            vec![
                LoopEvent::Usage {
                    input_tokens: n(&u["input_tokens"]),
                    output_tokens: n(&u["output_tokens"]),
                    cached_tokens: n(&u["cached_input_tokens"]),
                    cost_usd: None,
                },
                LoopEvent::Finished {
                    ok: true,
                    error: None,
                },
            ]
        }
        Some("turn.failed") => {
            vec![LoopEvent::Finished {
                ok: false,
                error: Some(s(&v["error"]["message"])).filter(|e| !e.is_empty()),
            }]
        }
        Some("error") => vec![LoopEvent::Finished {
            ok: false,
            error: Some(s(&v["message"])),
        }],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_stream() {
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"s-1","tools":["Bash"]}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Running tests"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"src/a.rs","old_string":"a"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.42,"usage":{"input_tokens":10,"cache_creation_input_tokens":5,"cache_read_input_tokens":100,"output_tokens":7}}"#,
            "not json",
        ];
        let ev: Vec<_> = lines.iter().flat_map(|l| parse_claude_line(l)).collect();
        assert_eq!(
            ev,
            vec![
                LoopEvent::Started {
                    session_id: "s-1".into()
                },
                LoopEvent::Message {
                    text: "Running tests".into()
                },
                LoopEvent::Tool {
                    name: "Bash".into(),
                    detail: "cargo test".into()
                },
                LoopEvent::Tool {
                    name: "Edit".into(),
                    detail: "src/a.rs".into()
                },
                LoopEvent::Usage {
                    input_tokens: 15,
                    output_tokens: 7,
                    cached_tokens: 100,
                    cost_usd: Some(0.42)
                },
                LoopEvent::Finished {
                    ok: true,
                    error: None
                },
            ]
        );
        let err =
            parse_claude_line(r#"{"type":"result","subtype":"error_max_turns","is_error":true}"#);
        assert_eq!(
            err[1],
            LoopEvent::Finished {
                ok: false,
                error: Some("error_max_turns".into())
            }
        );
    }

    #[test]
    fn codex_stream() {
        let lines = [
            r#"{"type":"thread.started","thread_id":"0199a213"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"bash -lc ls","status":"in_progress"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_2","type":"file_change","changes":[{"path":"src/a.rs","kind":"update"}]}}"#,
            r#"{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"Done."}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":24763,"cached_input_tokens":24448,"output_tokens":122,"reasoning_output_tokens":0}}"#,
        ];
        let ev: Vec<_> = lines.iter().flat_map(|l| parse_codex_line(l)).collect();
        assert_eq!(
            ev,
            vec![
                LoopEvent::Started {
                    session_id: "0199a213".into()
                },
                LoopEvent::Tool {
                    name: "shell".into(),
                    detail: "bash -lc ls".into()
                },
                LoopEvent::Tool {
                    name: "file_change".into(),
                    detail: "src/a.rs".into()
                },
                LoopEvent::Message {
                    text: "Done.".into()
                },
                LoopEvent::Usage {
                    input_tokens: 24763,
                    output_tokens: 122,
                    cached_tokens: 24448,
                    cost_usd: None
                },
                LoopEvent::Finished {
                    ok: true,
                    error: None
                },
            ]
        );
        assert_eq!(
            parse_codex_line(r#"{"type":"turn.failed","error":{"message":"rate limited"}}"#),
            vec![LoopEvent::Finished {
                ok: false,
                error: Some("rate limited".into())
            }]
        );
    }
}
