//! Logins for the factory's work sources and code hosts (docs/FACTORY.md
//! 4.2, 4.3, 7). Tokens live in the OS keychain; only the Jira sites and
//! emails and the GitLab server names are kept in a file, so the app can
//! list them without unlocking anything.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use agentscope_factory::sources::{self, Http, JiraLogin, SourceLogins};
use serde::{Deserialize, Serialize};
use specta::Type;

const SERVICE: &str = "dev.agentscope.app";
const GITHUB_ACCOUNT: &str = "factory:github";

/// Where tokens are kept. The keychain in the app, memory in tests.
pub trait Secrets: Send + Sync {
    fn get(&self, account: &str) -> Option<String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

pub struct Keychain;

impl Secrets for Keychain {
    fn get(&self, account: &str) -> Option<String> {
        keyring::Entry::new(SERVICE, account)
            .and_then(|e| e.get_password())
            .ok()
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        keyring::Entry::new(SERVICE, account)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| format!("Could not save to the system keychain: {e}"))
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match keyring::Entry::new(SERVICE, account).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("Could not remove it from the system keychain: {e}")),
        }
    }
}

/// What Settings shows. Never holds a token.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginsView {
    /// A GitHub token is saved in the keychain.
    pub github_token: bool,
    /// The `gh` CLI is signed in (used when no token is saved).
    pub github_cli: bool,
    pub jira: Vec<JiraSite>,
    /// GitLab servers with a saved token, like `gitlab.com`.
    pub gitlab: Vec<String>,
}

/// What `factory-logins.json` holds. Older versions saved only the Jira
/// list, which still loads.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LoginsFile {
    #[serde(default)]
    jira: Vec<JiraSite>,
    #[serde(default)]
    gitlab: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct JiraSite {
    pub site: String,
    pub email: String,
}

pub struct LoginStore {
    file: PathBuf,
    secrets: Box<dyn Secrets>,
    sites: Mutex<LoginsFile>,
}

fn jira_account(site: &str) -> String {
    format!("factory:jira:{}", sources::normalize_site(site))
}

fn gitlab_account(server: &str) -> String {
    format!("factory:gitlab:{server}")
}

/// `gitlab.acme.com` from what people paste (a scheme, a path, a port).
pub fn clean_server(server: &str) -> Result<String, String> {
    let s = server.trim();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let host = s.split('/').next().unwrap_or("").to_ascii_lowercase();
    let ok = host.contains('.')
        && !host.starts_with(['.', '-'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':');
    if ok {
        Ok(host)
    } else {
        Err("Use the GitLab address, like gitlab.com or gitlab.acme.com".into())
    }
}

/// `https://acme.atlassian.net` from what people paste (no scheme, a path).
pub fn clean_site(site: &str) -> Result<String, String> {
    let s = site.trim();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let host = s.split('/').next().unwrap_or("").to_ascii_lowercase();
    let ok = host.strip_suffix(".atlassian.net").is_some_and(|sub| {
        !sub.is_empty() && sub.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    });
    if ok {
        Ok(format!("https://{host}"))
    } else {
        Err("Use your Jira Cloud address, like https://acme.atlassian.net".into())
    }
}

impl LoginStore {
    pub fn open(data_dir: &Path, secrets: Box<dyn Secrets>) -> Self {
        let file = data_dir.join("factory-logins.json");
        let sites = std::fs::read(&file)
            .ok()
            .and_then(|b| {
                serde_json::from_slice::<LoginsFile>(&b).ok().or_else(|| {
                    serde_json::from_slice::<Vec<JiraSite>>(&b)
                        .ok()
                        .map(|jira| LoginsFile {
                            jira,
                            gitlab: Vec::new(),
                        })
                })
            })
            .unwrap_or_default();
        LoginStore {
            file,
            secrets,
            sites: Mutex::new(sites),
        }
    }

    fn sites(&self) -> std::sync::MutexGuard<'_, LoginsFile> {
        self.sites.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save_sites(&self, sites: &LoginsFile) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(sites).map_err(|e| e.to_string())?;
        let tmp = self.file.with_extension("json.tmp");
        std::fs::write(&tmp, body)
            .and_then(|_| std::fs::rename(&tmp, &self.file))
            .map_err(|e| format!("Could not save the logins list: {e}"))
    }

    pub fn view(&self, github_cli: bool) -> SourceLoginsView {
        let sites = self.sites().clone();
        SourceLoginsView {
            github_token: self.secrets.get(GITHUB_ACCOUNT).is_some(),
            github_cli,
            jira: sites.jira,
            gitlab: sites.gitlab,
        }
    }

    /// Saves a GitHub token, or forgets it when `token` is empty.
    pub fn set_github(&self, token: &str) -> Result<(), String> {
        let token = token.trim();
        if token.is_empty() {
            self.secrets.delete(GITHUB_ACCOUNT)
        } else {
            self.secrets.set(GITHUB_ACCOUNT, token)
        }
    }

    pub fn set_jira(&self, site: &str, email: &str, token: &str) -> Result<JiraSite, String> {
        let site = clean_site(site)?;
        let email = email.trim();
        if !email.contains('@') {
            return Err("Enter the email of your Atlassian account.".into());
        }
        if token.trim().is_empty() {
            return Err("Paste an API token from id.atlassian.com.".into());
        }
        self.secrets.set(&jira_account(&site), token.trim())?;
        let entry = JiraSite {
            site: site.clone(),
            email: email.into(),
        };
        let mut sites = self.sites();
        sites.jira.retain(|s| s.site != site);
        sites.jira.push(entry.clone());
        sites.jira.sort_by(|a, b| a.site.cmp(&b.site));
        self.save_sites(&sites)?;
        Ok(entry)
    }

    pub fn remove_jira(&self, site: &str) -> Result<(), String> {
        self.secrets.delete(&jira_account(site))?;
        let mut sites = self.sites();
        sites.jira.retain(|s| s.site != site);
        self.save_sites(&sites)
    }

    /// Saves a GitLab token for `server`. Returns the cleaned server name.
    pub fn set_gitlab(&self, server: &str, token: &str) -> Result<String, String> {
        let server = clean_server(server)?;
        if token.trim().is_empty() {
            return Err("Paste a GitLab personal access token with the api scope.".into());
        }
        self.secrets.set(&gitlab_account(&server), token.trim())?;
        let mut sites = self.sites();
        if !sites.gitlab.contains(&server) {
            sites.gitlab.push(server.clone());
            sites.gitlab.sort();
        }
        self.save_sites(&sites)?;
        Ok(server)
    }

    pub fn remove_gitlab(&self, server: &str) -> Result<(), String> {
        self.secrets.delete(&gitlab_account(server))?;
        let mut sites = self.sites();
        sites.gitlab.retain(|s| s != server);
        self.save_sites(&sites)
    }

    /// Everything a sync can sign in with. GitHub falls back to `gh`.
    pub fn logins(&self) -> SourceLogins {
        let mut jira = BTreeMap::new();
        let mut gitlab = BTreeMap::new();
        let sites = self.sites().clone();
        for server in &sites.gitlab {
            if let Some(token) = self.secrets.get(&gitlab_account(server)) {
                gitlab.insert(server.clone(), token);
            }
        }
        if let Ok(t) = std::env::var("GITLAB_TOKEN") {
            if !t.trim().is_empty() {
                gitlab.entry("*".into()).or_insert(t);
            }
        }
        for s in sites.jira.iter() {
            if let Some(token) = self.secrets.get(&jira_account(&s.site)) {
                jira.insert(
                    s.site.clone(),
                    JiraLogin {
                        email: s.email.clone(),
                        token,
                    },
                );
            }
        }
        SourceLogins {
            github_token: self.secrets.get(GITHUB_ACCOUNT).or_else(sources::gh_token),
            jira,
            gitlab,
        }
    }
}

/// Checks a GitLab token by asking who it is. Returns the user name.
pub fn test_gitlab(http: &dyn Http, server: &str, token: &str) -> Result<String, String> {
    let server = clean_server(server)?;
    let me = http.get(
        &format!("https://{server}/api/v4/user"),
        &[
            ("Accept", "application/json".into()),
            ("PRIVATE-TOKEN", token.trim().to_string()),
        ],
    )?;
    Ok(me["username"]
        .as_str()
        .map(|u| format!("@{u}"))
        .unwrap_or_else(|| "your account".into()))
}

/// Checks a Jira login by asking who it is. Returns the display name.
pub fn test_jira(http: &dyn Http, site: &str, email: &str, token: &str) -> Result<String, String> {
    let site = clean_site(site)?;
    let me = http.get(
        &format!("{site}/rest/api/3/myself"),
        &[
            ("Accept", "application/json".into()),
            ("Authorization", sources::basic_auth(email, token)),
        ],
    )?;
    Ok(me["displayName"]
        .as_str()
        .unwrap_or("your account")
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, String>>);

    impl Secrets for Memory {
        fn get(&self, a: &str) -> Option<String> {
            self.0.lock().unwrap().get(a).cloned()
        }
        fn set(&self, a: &str, s: &str) -> Result<(), String> {
            self.0.lock().unwrap().insert(a.into(), s.into());
            Ok(())
        }
        fn delete(&self, a: &str) -> Result<(), String> {
            self.0.lock().unwrap().remove(a);
            Ok(())
        }
    }

    #[test]
    fn sites_are_cleaned_and_cloud_only() {
        assert_eq!(
            clean_site(" acme.atlassian.net/jira/software ").unwrap(),
            "https://acme.atlassian.net"
        );
        assert_eq!(
            clean_site("https://Acme-2.atlassian.net/").unwrap(),
            "https://acme-2.atlassian.net"
        );
        assert!(clean_site("https://jira.acme.com").is_err());
        assert!(clean_site("https://.atlassian.net").is_err());
    }

    #[test]
    fn jira_logins_keep_tokens_out_of_the_file() {
        let data = tempfile::tempdir().unwrap();
        let store = LoginStore::open(data.path(), Box::new(Memory::default()));
        store
            .set_jira("acme.atlassian.net", "me@acme.com", " secret ")
            .unwrap();
        let file = std::fs::read_to_string(data.path().join("factory-logins.json")).unwrap();
        assert!(file.contains("me@acme.com") && !file.contains("secret"));
        let logins = store.logins();
        let l = logins.jira_for("https://acme.atlassian.net").unwrap();
        assert_eq!(
            (l.email.as_str(), l.token.as_str()),
            ("me@acme.com", "secret")
        );
        assert_eq!(store.view(false).jira.len(), 1);
        store.remove_jira("https://acme.atlassian.net").unwrap();
        assert!(store.logins().jira.is_empty());
        assert!(store.set_jira("acme.atlassian.net", "nope", "t").is_err());
    }

    #[test]
    fn github_token_can_be_saved_and_cleared() {
        let data = tempfile::tempdir().unwrap();
        let store = LoginStore::open(data.path(), Box::new(Memory::default()));
        store.set_github("ghp_x").unwrap();
        assert!(store.view(false).github_token);
        assert_eq!(store.logins().github_token.as_deref(), Some("ghp_x"));
        store.set_github("").unwrap();
        assert!(!store.view(false).github_token);
    }

    #[test]
    fn gitlab_tokens_are_per_server_and_old_files_still_load() {
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            data.path().join("factory-logins.json"),
            r#"[{"site":"https://acme.atlassian.net","email":"me@acme.com"}]"#,
        )
        .unwrap();
        let store = LoginStore::open(data.path(), Box::new(Memory::default()));
        assert_eq!(store.view(false).jira.len(), 1);
        assert_eq!(
            store
                .set_gitlab("https://GitLab.acme.com/team/app", " glpat ")
                .unwrap(),
            "gitlab.acme.com"
        );
        assert!(store.set_gitlab("not a host", "t").is_err());
        let file = std::fs::read_to_string(data.path().join("factory-logins.json")).unwrap();
        assert!(file.contains("gitlab.acme.com") && !file.contains("glpat"));
        assert_eq!(store.view(false).gitlab, vec!["gitlab.acme.com"]);
        assert_eq!(
            store
                .logins()
                .gitlab
                .get("gitlab.acme.com")
                .map(String::as_str),
            Some("glpat")
        );
        store.remove_gitlab("gitlab.acme.com").unwrap();
        assert!(store.view(false).gitlab.is_empty());
        // Reopening keeps the Jira site in the new file shape.
        let again = LoginStore::open(data.path(), Box::new(Memory::default()));
        assert_eq!(again.view(false).jira.len(), 1);
    }
}
