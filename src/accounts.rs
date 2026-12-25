//! Multi-instance GitLab account management using API 1.26 `secretGroups` and `storage`.
//!
//! Each configured account stores its non-secret metadata (`id`, `name`, `web`, `host`)
//! in plugin `storage` under `accounts:list`, while its personal access token lives in
//! the OS keychain under the `accounts` secret group (`accounts/<id>`), injected into
//! HTTP headers via `{{secret:accounts/<id>}}`.
//!
//! The legacy single-instance `server` setting + `token` secret continues to work
//! seamlessly as the default account when no matching group account exists.

use openidea_plugin::host;
use serde::{Deserialize, Serialize};

use crate::git::{self, RemoteProject};

const STORAGE_KEY: &str = "accounts:list";
pub const DEFAULT_TOKEN_PLACEHOLDER: &str = "{{secret:token}}";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub host: String,
    /// `https://host` or `http://host`, without trailing slash.
    pub web: String,
}

impl Account {
    pub fn secret_name(&self) -> String {
        format!("accounts/{}", self.id)
    }

    pub fn token_placeholder(&self) -> String {
        format!("{{{{secret:accounts/{}}}}}", self.id)
    }

    pub fn has_token(&self) -> bool {
        host::secret_is_set(&self.secret_name())
    }

    pub fn to_remote_project(&self, project: String) -> RemoteProject {
        RemoteProject {
            host: self.host.clone(),
            project,
            web: self.web.clone(),
        }
    }
}

/// Resolved server endpoint plus the `{{secret:...}}` placeholder to send on requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedServer {
    pub remote: RemoteProject,
    pub secret_name: String,
    pub token_placeholder: String,
    pub label: String,
}

impl ResolvedServer {
    pub fn token_ready(&self) -> bool {
        host::secret_is_set(&self.secret_name)
    }

    pub fn with_project(&self, project: String) -> Self {
        let mut copy = self.clone();
        copy.remote.project = project;
        copy
    }
}

pub fn load_accounts() -> Vec<Account> {
    let Ok(Some(raw)) = host::storage::get(STORAGE_KEY) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_accounts(accounts: &[Account]) -> Result<(), String> {
    let raw = serde_json::to_string(accounts).map_err(|e| e.to_string())?;
    host::storage::set(STORAGE_KEY, &raw).map_err(|e| e.to_string())
}

pub fn make_account_id(host: &str) -> String {
    let mut id: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    id = id.trim_matches('-').to_owned();
    if id.is_empty() {
        "gitlab".into()
    } else {
        id.chars().take(48).collect()
    }
}

pub fn add_account(url: &str, label: Option<&str>, token: &str) -> Result<Account, String> {
    let parsed = git::server_from_setting(Some(url))?;
    let mut accounts = load_accounts();
    let base_id = make_account_id(&parsed.host);
    let id = if let Some(existing) = accounts.iter().find(|a| git::same_host(&a.host, &parsed.host)) {
        existing.id.clone()
    } else {
        let mut candidate = base_id.clone();
        let mut n = 2u32;
        while accounts.iter().any(|a| a.id == candidate) {
            candidate = format!("{base_id}-{n}");
            n += 1;
        }
        candidate
    };
    let label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| parsed.host.clone());
    let account = Account {
        id: id.clone(),
        label,
        host: parsed.host,
        web: parsed.web,
    };
    host::secret_set(&account.secret_name(), token).map_err(|e| e.to_string())?;
    if let Some(slot) = accounts.iter_mut().find(|a| a.id == id) {
        *slot = account.clone();
    } else {
        accounts.push(account.clone());
    }
    save_accounts(&accounts)?;
    Ok(account)
}

pub fn remove_account(id: &str) -> Result<bool, String> {
    let mut accounts = load_accounts();
    let before = accounts.len();
    accounts.retain(|a| a.id != id);
    if accounts.len() == before {
        return Ok(false);
    }
    let _ = host::secret_delete(&format!("accounts/{id}"));
    save_accounts(&accounts)?;
    Ok(true)
}

/// Returns all configured servers: saved multi-instance accounts plus the default setting server
/// (if not already covered by an account with the same host).
pub fn all_servers() -> Result<Vec<ResolvedServer>, String> {
    let mut out = Vec::new();
    for acc in load_accounts() {
        out.push(ResolvedServer {
            remote: acc.to_remote_project(String::new()),
            secret_name: acc.secret_name(),
            token_placeholder: acc.token_placeholder(),
            label: acc.label,
        });
    }
    let default_remote = git::server_from_setting(host::setting_string("server").as_deref())?;
    if !out
        .iter()
        .any(|s| git::same_host(&s.remote.host, &default_remote.host))
    {
        out.push(ResolvedServer {
            label: default_remote.host.clone(),
            remote: default_remote,
            secret_name: "token".into(),
            token_placeholder: DEFAULT_TOKEN_PLACEHOLDER.into(),
        });
    }
    if let Some(extra_raw) = host::setting_string("extraServer")
        && !extra_raw.trim().is_empty()
        && let Ok(extra_remote) = git::server_from_setting(Some(&extra_raw))
        && !out
            .iter()
            .any(|s| git::same_host(&s.remote.host, &extra_remote.host))
    {
        out.push(ResolvedServer {
            label: extra_remote.host.clone(),
            remote: extra_remote,
            secret_name: "token".into(),
            token_placeholder: DEFAULT_TOKEN_PLACEHOLDER.into(),
        });
    }
    Ok(out)
}

/// Resolves the primary/default server (prefers matching the `server` setting, otherwise first saved account).
pub fn default_server() -> Result<ResolvedServer, String> {
    let configured = git::server_from_setting(host::setting_string("server").as_deref())?;
    if let Some(acc) = load_accounts()
        .into_iter()
        .find(|a| git::same_host(&a.host, &configured.host))
    {
        return Ok(ResolvedServer {
            remote: acc.to_remote_project(String::new()),
            secret_name: acc.secret_name(),
            token_placeholder: acc.token_placeholder(),
            label: acc.label,
        });
    }
    Ok(ResolvedServer {
        label: configured.host.clone(),
        remote: configured,
        secret_name: "token".into(),
        token_placeholder: DEFAULT_TOKEN_PLACEHOLDER.into(),
    })
}

/// Finds the best matching `(remote_name, ResolvedServer)` for a project's git remotes across
/// all configured GitLab instances, preferring `preferred_remote` (if set), then `origin`.
pub fn match_any_remote(
    remotes: &[(String, String)],
) -> Result<(String, ResolvedServer), String> {
    match_any_remote_preferring(remotes, None)
}

pub fn match_any_remote_preferring(
    remotes: &[(String, String)],
    preferred_remote: Option<&str>,
) -> Result<(String, ResolvedServer), String> {
    let servers = all_servers()?;
    let mut found: Vec<(String, ResolvedServer)> = Vec::new();
    for (name, url) in remotes {
        if let Some(parsed) = git::parse_remote(url)
            && let Some(server) = servers
                .iter()
                .find(|s| git::same_host(&s.remote.host, &parsed.host))
            {
                found.push((name.clone(), server.with_project(parsed.project)));
            }
    }
    let Some((name, resolved)) = preferred_remote
        .and_then(|pref| found.iter().find(|(name, _)| name == pref).cloned())
        .or_else(|| found.iter().find(|(name, _)| name == "origin").cloned())
        .or_else(|| found.first().cloned())
    else {
        let primary = default_server()?;
        return Err(format!("NO_REMOTE:{}", primary.remote.web));
    };
    if !git::safe_remote(&name) {
        return Err("UNSAFE_REMOTE".into());
    }
    Ok((name, resolved))
}

/// Resolves a `ResolvedServer` for an arbitrary `RemoteProject` (used when opening/pinning an MR by URL).
pub fn resolve_for_remote(remote: RemoteProject) -> Result<ResolvedServer, String> {
    let servers = all_servers()?;
    if let Some(server) = servers
        .into_iter()
        .find(|s| git::same_host(&s.remote.host, &remote.host))
    {
        return Ok(server.with_project(remote.project));
    }
    Ok(ResolvedServer {
        label: remote.host.clone(),
        remote,
        secret_name: "token".into(),
        token_placeholder: DEFAULT_TOKEN_PLACEHOLDER.into(),
    })
}

/// A GitLab server credential discovered from local machine tooling (never persisted in plaintext).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredAccount {
    pub url: String,
    pub host: String,
    pub source: String,
    pub token: String,
}

/// Parses `~/.config/glab-cli/config.yml` `hosts:` entries into discovered accounts.
pub fn parse_glab_config(yaml: &str) -> Vec<DiscoveredAccount> {
    let mut out = Vec::new();
    let mut in_hosts = false;
    let mut current_host: Option<String> = None;
    let mut current_host_indent: usize = 0;
    let mut current_token: Option<String> = None;
    let mut current_proto: Option<String> = None;

    let flush = |out: &mut Vec<DiscoveredAccount>,
                 host: &mut Option<String>,
                 token: &mut Option<String>,
                 proto: &mut Option<String>| {
        if let (Some(h), Some(t)) = (host.take(), token.take()) {
            let h = h.trim().trim_matches('"').trim_matches('\'');
            let t = t.trim().trim_matches('"').trim_matches('\'');
            if !h.is_empty() && !t.is_empty() {
                let scheme = match proto.take().as_deref() {
                    Some("http") => "http",
                    _ => "https",
                };
                let url = if h.starts_with("http://") || h.starts_with("https://") {
                    h.trim_end_matches('/').to_owned()
                } else {
                    format!("{scheme}://{h}")
                };
                if let Ok(parsed) = git::server_from_setting(Some(&url)) {
                    out.push(DiscoveredAccount {
                        url: parsed.web,
                        host: parsed.host,
                        source: "glab".into(),
                        token: t.to_owned(),
                    });
                }
            }
        }
        *proto = None;
    };

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();
        if indent == 0 {
            flush(&mut out, &mut current_host, &mut current_token, &mut current_proto);
            in_hosts = trimmed == "hosts:" || trimmed.starts_with("hosts:");
            current_host_indent = 0;
            continue;
        }
        if !in_hosts {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(':') {
            let key = key.trim().trim_matches('"').trim_matches('\'');
            let val = val.trim();
            if val.is_empty() && (current_host.is_none() || indent <= current_host_indent) {
                flush(&mut out, &mut current_host, &mut current_token, &mut current_proto);
                current_host = Some(key.to_owned());
                current_host_indent = indent;
            } else if current_host.is_some() && indent > current_host_indent {
                let val_clean = val
                    .split(" #")
                    .next()
                    .unwrap_or(val)
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                match key {
                    "token" if !val_clean.is_empty() => current_token = Some(val_clean.to_owned()),
                    "api_protocol" if !val_clean.is_empty() => {
                        current_proto = Some(val_clean.to_ascii_lowercase())
                    }
                    _ => {}
                }
            }
        }
    }
    flush(&mut out, &mut current_host, &mut current_token, &mut current_proto);
    out
}

/// Parses `~/.git-credentials` lines (`https://user:token@host[:port][/path]`).
pub fn parse_git_credentials(text: &str) -> Vec<DiscoveredAccount> {
    let mut out = Vec::new();
    let mut seen_hosts = std::collections::HashSet::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((scheme, rest)) = line.split_once("://") else {
            continue;
        };
        if scheme != "https" && scheme != "http" {
            continue;
        }
        let Some((userinfo, host_and_path)) = rest.split_once('@') else {
            continue;
        };
        let Some((_, raw_pass)) = userinfo.split_once(':') else {
            continue;
        };
        let token = percent_decode(raw_pass);
        if token.trim().is_empty() {
            continue;
        }
        let hostport = host_and_path.split('/').next().unwrap_or("").trim();
        if hostport.is_empty() {
            continue;
        }
        let url = format!("{scheme}://{hostport}");
        if let Ok(parsed) = git::server_from_setting(Some(&url))
            && seen_hosts.insert(parsed.host.clone())
        {
            out.push(DiscoveredAccount {
                url: parsed.web,
                host: parsed.host,
                source: "git-credentials".into(),
                token,
            });
        }
    }
    out
}

/// Extracts `password=<token>` from `git credential fill` stdout.
pub fn parse_git_credential_fill(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        if let Some(pass) = line.strip_prefix("password=") {
            let trimmed = pass.trim_end_matches('\r');
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn discover_from_glab() -> Result<Vec<DiscoveredAccount>, openidea_plugin::Error> {
    let content = host::fs::read_file("~/.config/glab-cli/config.yml")?;
    Ok(parse_glab_config(&content))
}

pub fn discover_from_git_credentials() -> Result<Vec<DiscoveredAccount>, openidea_plugin::Error> {
    let content = host::fs::read_file("~/.git-credentials")?;
    Ok(parse_git_credentials(&content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_glab_cli_multi_host_config() {
        let yaml = r#"
git_protocol: ssh
hosts:
  gitlab.com:
    token: glpat-abc123
    api_protocol: https
  git.corp.local:
    token: "glpat-corp456"
    api_protocol: http
  empty.example.com:
    token: ""
"#;
        let found = parse_glab_config(yaml);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].url, "https://gitlab.com");
        assert_eq!(found[0].token, "glpat-abc123");
        assert_eq!(found[1].url, "http://git.corp.local");
        assert_eq!(found[1].token, "glpat-corp456");
    }

    #[test]
    fn parses_git_credentials_with_percent_decoding() {
        let text = "\
https://oauth2:glpat-a%2Fb@gitlab.example.com:8443/group/repo.git
http://user:secret123@git.internal
";
        let found = parse_git_credentials(text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].url, "https://gitlab.example.com:8443");
        assert_eq!(found[0].token, "glpat-a/b");
        assert_eq!(found[1].url, "http://git.internal");
        assert_eq!(found[1].token, "secret123");
    }

    #[test]
    fn parses_git_credential_fill_output() {
        let out = "protocol=https\nhost=gitlab.com\nusername=oauth2\npassword=glpat-xyz\n";
        assert_eq!(parse_git_credential_fill(out).as_deref(), Some("glpat-xyz"));
        assert_eq!(parse_git_credential_fill("protocol=https\n"), None);
    }
}
