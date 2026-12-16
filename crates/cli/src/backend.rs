//! Where commands go: the running desktop app's local API when it is up,
//! otherwise the factory store on disk, opened in this process.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agentscope_factory::api::parse_states;
use agentscope_factory::runner::Progress;
use agentscope_factory::service::{AddRequest, DecisionRequest};
use agentscope_factory::{Factory, ItemId};
use agentscope_protocol::{ingest_info_path, IngestInfo, TOKEN_HEADER};
use serde_json::{json, Value};

pub type Res = Result<Value, String>;

pub struct AppClient {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl AppClient {
    /// The app's API, if `ingest.json` names one that answers.
    pub fn connect(data_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(ingest_info_path(data_dir)).ok()?;
        let info: IngestInfo = serde_json::from_str(&text).ok()?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        let base = format!("http://127.0.0.1:{}", info.port);
        let ok = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .new_agent()
            .get(format!("{base}/v1/health"))
            .call()
            .is_ok();
        ok.then_some(AppClient {
            base,
            token: info.token,
            agent,
        })
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Res {
        let url = format!("{}{path}", self.base);
        let resp = match (method, body) {
            ("GET", _) => self
                .agent
                .get(&url)
                .header(TOKEN_HEADER, &self.token)
                .call(),
            (_, Some(b)) => self
                .agent
                .post(&url)
                .header(TOKEN_HEADER, &self.token)
                .send_json(&b),
            (_, None) => self
                .agent
                .post(&url)
                .header(TOKEN_HEADER, &self.token)
                .send_empty(),
        };
        let mut resp = resp.map_err(|e| format!("could not reach the AgentScope app: {e}"))?;
        let status = resp.status();
        if status.as_u16() == 401 {
            return Err("the app refused the token in ingest.json; restart AgentScope".into());
        }
        let v: Value = resp
            .body_mut()
            .read_json()
            .map_err(|e| format!("bad answer from the app ({status}): {e}"))?;
        if status.is_success() {
            Ok(v)
        } else {
            Err(v["error"]
                .as_str()
                .map_or_else(|| v.to_string(), str::to_string))
        }
    }

    /// Prints each server-sent event as one JSON line until the app stops.
    pub fn watch(&self, mut on: impl FnMut(&str, &str)) -> Result<(), String> {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(true)
            .build()
            .new_agent();
        let resp = agent
            .get(format!("{}/v1/factory/events", self.base))
            .header(TOKEN_HEADER, &self.token)
            .call()
            .map_err(|e| e.to_string())?;
        let reader = BufReader::new(resp.into_body().into_reader());
        let mut event = String::from("message");
        for line in reader.lines() {
            let line = line.map_err(|e| e.to_string())?;
            if let Some(name) = line.strip_prefix("event:") {
                event = name.trim().to_string();
            } else if let Some(data) = line.strip_prefix("data:") {
                on(&event, data.trim());
            } else if line.is_empty() {
                event = "message".into();
            }
        }
        Ok(())
    }
}

pub enum Backend {
    App(AppClient),
    Local(Arc<Factory>),
}

fn enc<T: serde::Serialize>(r: Result<T, agentscope_factory::FactoryError>) -> Res {
    r.map_err(|e| e.to_string())
        .map(|v| serde_json::to_value(v).expect("serializable"))
}

/// `?a=b&c=d` with each value percent-encoded.
fn query(pairs: &[(&str, Option<&str>)]) -> String {
    let parts: Vec<String> = pairs
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k}={}", pct(v))))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl Backend {
    /// The app when it is running; otherwise the store in `data_dir`.
    pub fn connect(data_dir: &Path, local_only: bool) -> Result<Self, String> {
        if !local_only {
            if let Some(app) = AppClient::connect(data_dir) {
                return Ok(Backend::App(app));
            }
        }
        Factory::open(data_dir)
            .map(Backend::Local)
            .map_err(|e| e.to_string())
    }

    pub fn is_app(&self) -> bool {
        matches!(self, Backend::App(_))
    }

    pub fn status(&self) -> Res {
        match self {
            Backend::App(c) => c.call("GET", "/v1/factory/status", None),
            Backend::Local(f) => enc(f.status()),
        }
    }

    pub fn list(&self, repo: Option<&Path>, states: Option<&str>) -> Res {
        match self {
            Backend::App(c) => {
                let repo = repo.map(|r| r.to_string_lossy().into_owned());
                c.call(
                    "GET",
                    &format!(
                        "/v1/factory/items{}",
                        query(&[("repo", repo.as_deref()), ("state", states)])
                    ),
                    None,
                )
            }
            Backend::Local(f) => {
                let states = parse_states(states).map_err(|e| e.to_string())?;
                enc(f.list(repo, &states))
            }
        }
    }

    pub fn add(&self, req: AddRequest) -> Res {
        match self {
            Backend::App(c) => c.call("POST", "/v1/factory/items", Some(json!(req))),
            Backend::Local(f) => enc(f.add(req)),
        }
    }

    pub fn get(&self, id: &str) -> Res {
        match self {
            Backend::App(c) => c.call("GET", &format!("/v1/factory/items/{}", pct(id)), None),
            Backend::Local(f) => enc(f.get(&ItemId(id.into()))),
        }
    }

    /// In the app the loop starts in the background and this returns the
    /// claimed item. Locally the loop runs here and `on` sees every step.
    pub fn run(&self, id: Option<&str>, repo: Option<&Path>, on: impl FnMut(&Progress)) -> Res {
        match self {
            Backend::App(c) => match id {
                Some(id) => c.call("POST", &format!("/v1/factory/items/{}/run", pct(id)), None),
                None => c.call(
                    "POST",
                    "/v1/factory/run",
                    Some(json!({ "repo": repo.map(|r| r.to_string_lossy()) })),
                ),
            },
            Backend::Local(f) => {
                let id = id.map(|i| ItemId(i.into()));
                enc(f.run_blocking(id.as_ref(), repo, on))
            }
        }
    }

    pub fn decide(&self, req: DecisionRequest) -> Res {
        match self {
            Backend::App(c) => c.call("POST", "/v1/factory/decision", Some(json!(req))),
            Backend::Local(f) => enc(f.decide(req)),
        }
    }

    pub fn requeue(&self, id: &str) -> Res {
        match self {
            Backend::App(c) => c.call(
                "POST",
                &format!("/v1/factory/items/{}/requeue", pct(id)),
                None,
            ),
            Backend::Local(f) => enc(f.requeue(&ItemId(id.into()))),
        }
    }

    pub fn close(&self, id: &str, reason: &str) -> Res {
        match self {
            Backend::App(c) => c.call(
                "POST",
                &format!("/v1/factory/items/{}/close", pct(id)),
                Some(json!({ "reason": reason })),
            ),
            Backend::Local(f) => enc(f.close(&ItemId(id.into()), reason.into())),
        }
    }

    pub fn set_paused(&self, paused: bool) -> Res {
        match self {
            Backend::App(c) => c.call(
                "POST",
                if paused {
                    "/v1/factory/pause"
                } else {
                    "/v1/factory/resume"
                },
                None,
            ),
            Backend::Local(_) => Err("pause and resume need the AgentScope app running".into()),
        }
    }

    pub fn lessons(&self, repo: &Path) -> Res {
        match self {
            Backend::App(c) => {
                let r = repo.to_string_lossy();
                c.call(
                    "GET",
                    &format!("/v1/factory/lessons{}", query(&[("repo", Some(&r))])),
                    None,
                )
            }
            Backend::Local(f) => enc(f.lessons(repo)),
        }
    }
}

impl Backend {
    /// Reads the repo's GitHub and Jira sources now. Through the app it uses
    /// the logins saved there; locally, `GITHUB_TOKEN`, `gh` and `JIRA_*`.
    pub fn sync(&self, repo: &Path) -> Res {
        match self {
            Backend::App(c) => c.call(
                "POST",
                "/v1/factory/sync",
                Some(json!({ "repo": repo.to_string_lossy() })),
            ),
            Backend::Local(f) => enc(f.sync_now(repo)),
        }
    }
}

/// The git repo around `dir`, or `dir` itself.
pub fn repo_root(dir: &Path) -> PathBuf {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    #[test]
    fn percent_encodes_query_values() {
        assert_eq!(
            super::query(&[("repo", Some("/a b/c")), ("state", None)]),
            "?repo=%2Fa%20b%2Fc"
        );
        assert_eq!(super::query(&[("x", None)]), "");
    }
}
