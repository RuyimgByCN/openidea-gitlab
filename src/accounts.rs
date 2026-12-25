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
const LEGACY_TOKEN_ORIGIN_KEY: &str = "legacy:token:origin";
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
}

/// A credential bound strictly to a single canonical server origin (`scheme://host[:port]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenBinding {
    pub origin: String,
    pub secret_name: String,
    pub placeholder: String,
}

/// Authentication state for a `ResolvedServer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerAuth {
    /// Credential bound strictly to `binding.origin`.
    Bound(TokenBinding),
    /// No credential is bound to this origin; authenticated calls must fail and prompt setup.
    Missing,
    /// Explicitly unauthenticated read-only access (e.g. public MR opened by URL).
    /// GET requests omit `PRIVATE-TOKEN`; write requests are refused.
    Anonymous,
}

/// Resolved server endpoint plus its origin-bound authentication state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedServer {
    pub remote: RemoteProject,
    pub auth: ServerAuth,
    pub label: String,
}

impl ResolvedServer {
    pub fn token_ready(&self) -> bool {
        match &self.auth {
            ServerAuth::Bound(binding) => {
                git::is_https_origin(&self.remote.web)
                    && git::same_origin(&binding.origin, &self.remote.web)
                    && host::secret_is_set(&binding.secret_name)
            }
            ServerAuth::Missing | ServerAuth::Anonymous => false,
        }
    }

    pub fn unauthenticated(remote: RemoteProject) -> Self {
        Self {
            label: remote.host.clone(),
            remote,
            auth: ServerAuth::Anonymous,
        }
    }

    pub fn with_project(&self, project: String) -> Self {
        let mut copy = self.clone();
        copy.remote.project = project;
        copy
    }
}

/// Returns `true` when the legacy `token` secret is set in Settings but has no explicitly
/// confirmed origin binding recorded in storage yet.
pub fn has_unbound_legacy_token() -> bool {
    if !host::secret_is_set("token") {
        return false;
    }
    match host::storage::get(LEGACY_TOKEN_ORIGIN_KEY) {
        Ok(Some(v)) => git::normalize_origin(&v).is_none(),
        Ok(None) | Err(_) => true,
    }
}

/// Explicitly binds the existing legacy `token` secret to a canonical HTTPS origin
/// (`https://host[:port]`) after user confirmation. Fails if the origin is not HTTPS or
/// if the binding cannot be persisted to storage.
pub fn bind_legacy_token_origin(origin: &str) -> Result<String, String> {
    if !host::secret_is_set("token") {
        return Err("No legacy token is set in Settings › Plugins › GitLab.".into());
    }
    let parsed = git::server_from_setting(Some(origin))?;
    if !git::is_https_origin(&parsed.web) {
        return Err(format!(
            "HTTPS is required for GitLab tokens. Use {} instead of {}.",
            git::suggest_https_origin(&parsed.web),
            parsed.web
        ));
    }
    host::storage::set(LEGACY_TOKEN_ORIGIN_KEY, &parsed.web).map_err(|e| e.to_string())?;
    Ok(parsed.web)
}

/// Returns a `ServerAuth` binding the legacy `token` secret to `origin` ONLY if the origin
/// is HTTPS, the legacy token is set, AND an explicit origin binding matching that exact origin
/// (scheme, host, port) is readable from storage.
fn legacy_token_binding_for(origin: &str) -> ServerAuth {
    let Some((scheme, _, canonical)) = git::normalize_origin(origin) else {
        return ServerAuth::Missing;
    };
    if scheme != "https" {
        return ServerAuth::Missing;
    }
    if !host::secret_is_set("token") {
        let _ = host::storage::delete(LEGACY_TOKEN_ORIGIN_KEY);
        return ServerAuth::Missing;
    }
    let Ok(Some(bound_origin)) = host::storage::get(LEGACY_TOKEN_ORIGIN_KEY) else {
        return ServerAuth::Missing;
    };
    if git::same_origin(&bound_origin, &canonical) {
        ServerAuth::Bound(TokenBinding {
            origin: canonical,
            secret_name: "token".into(),
            placeholder: DEFAULT_TOKEN_PLACEHOLDER.into(),
        })
    } else {
        ServerAuth::Missing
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
    if !git::is_https_origin(&parsed.web) {
        return Err(format!(
            "HTTPS is required for GitLab tokens. Use {} instead of {}.",
            git::suggest_https_origin(&parsed.web),
            parsed.web
        ));
    }
    let mut accounts = load_accounts();
    let base_id = make_account_id(&parsed.host);
    let id = if let Some(existing) = accounts
        .iter()
        .find(|a| git::same_origin(&a.web, &parsed.web))
    {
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

/// Reads enabled `(label, canonical_web)` rows from the Settings `instances` array.
pub fn settings_instances() -> Vec<(String, String)> {
    let Some(raw) = host::setting("instances") else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows {
        let enabled = row.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        if !enabled {
            continue;
        }
        let Some(url) = row.get("url").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        if let Ok(parsed) = git::server_from_setting(Some(url)) {
            let label = row
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&parsed.host)
                .to_owned();
            if !out.iter().any(|(_, w): &(String, String)| git::same_origin(w, &parsed.web)) {
                out.push((label, parsed.web));
            }
        }
    }
    out
}

/// Returns all configured servers: saved multi-instance accounts, enabled Settings `instances`
/// (with `ServerAuth::Missing` until an origin-bound token is saved), plus the default setting server
/// (if not already covered by an account with the exact same origin).
///
/// The optional `extraServer` and `instances` settings never reuse the legacy `token` secret.
pub fn all_servers() -> Result<Vec<ResolvedServer>, String> {
    let mut out = Vec::new();
    for acc in load_accounts() {
        let Some((scheme, host, canonical_web)) = git::normalize_origin(&acc.web) else {
            continue;
        };
        let remote = RemoteProject {
            host,
            project: String::new(),
            web: canonical_web.clone(),
        };
        let auth = if scheme == "https" {
            ServerAuth::Bound(TokenBinding {
                origin: canonical_web,
                secret_name: acc.secret_name(),
                placeholder: acc.token_placeholder(),
            })
        } else {
            ServerAuth::Missing
        };
        out.push(ResolvedServer {
            remote,
            auth,
            label: acc.label,
        });
    }
    for (label, url) in settings_instances() {
        if let Ok(parsed) = git::server_from_setting(Some(&url))
            && !out.iter().any(|s| git::same_origin(&s.remote.web, &parsed.web))
        {
            out.push(ResolvedServer {
                label,
                remote: parsed,
                auth: ServerAuth::Missing,
            });
        }
    }
    let default_remote = git::server_from_setting(host::setting_string("server").as_deref())?;
    if !out
        .iter()
        .any(|s| git::same_origin(&s.remote.web, &default_remote.web))
    {
        let auth = legacy_token_binding_for(&default_remote.web);
        out.push(ResolvedServer {
            label: default_remote.host.clone(),
            remote: default_remote,
            auth,
        });
    }
    Ok(out)
}

/// Resolves the primary/default server (prefers a saved account with the exact `server` origin,
/// otherwise uses the `server` setting with the legacy `token` only if bound to that exact origin).
pub fn default_server() -> Result<ResolvedServer, String> {
    let configured = git::server_from_setting(host::setting_string("server").as_deref())?;
    if let Some(acc) = load_accounts()
        .into_iter()
        .find(|a| git::same_origin(&a.web, &configured.web))
    {
        return Ok(ResolvedServer {
            remote: RemoteProject {
                host: configured.host,
                project: String::new(),
                web: configured.web.clone(),
            },
            auth: ServerAuth::Bound(TokenBinding {
                origin: configured.web,
                secret_name: acc.secret_name(),
                placeholder: acc.token_placeholder(),
            }),
            label: acc.label,
        });
    }
    let auth = legacy_token_binding_for(&configured.web);
    Ok(ResolvedServer {
        label: configured.host.clone(),
        remote: configured,
        auth,
    })
}

/// Finds the best matching `(remote_name, ResolvedServer)` for a project's git remotes across
/// all configured GitLab instances, preferring `preferred_remote` (if set), then `origin`.
///
/// HTTP/HTTPS remotes require an exact origin match (scheme, host, and port).
/// SSH remotes (which carry no HTTP scheme/port) match by host and always send requests to the
/// matched account's own bound origin.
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
        if let Some(parsed) = git::parse_remote(url) {
            let matched = if git::is_ssh_remote(url) {
                servers
                    .iter()
                    .find(|s| git::same_origin(&s.remote.web, &parsed.web))
                    .or_else(|| {
                        servers
                            .iter()
                            .find(|s| git::same_host(&s.remote.host, &parsed.host))
                    })
            } else {
                servers
                    .iter()
                    .find(|s| git::same_origin(&s.remote.web, &parsed.web))
            };
            if let Some(server) = matched {
                found.push((name.clone(), server.with_project(parsed.project)));
            }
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

/// Resolves an authenticated `ResolvedServer` for an arbitrary `RemoteProject` (e.g. MR by URL)
/// ONLY when a configured account or legacy token is bound to the exact origin (scheme, host, port).
/// Returns `Ok(None)` when no credential is bound to that origin.
pub fn resolve_for_remote(remote: &RemoteProject) -> Result<Option<ResolvedServer>, String> {
    let servers = all_servers()?;
    if let Some(server) = servers
        .into_iter()
        .find(|s| git::same_origin(&s.remote.web, &remote.web) && s.token_ready())
    {
        return Ok(Some(server.with_project(remote.project.clone())));
    }
    Ok(None)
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
            && seen_hosts.insert(parsed.web.clone())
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

const NON_GITLAB_HOSTS: &[&str] = &[
    "github.com",
    "ssh.github.com",
    "gitee.com",
    "bitbucket.org",
    "codeberg.org",
    "gitcode.com",
    "sr.ht",
    "git.sr.ht",
    "dev.azure.com",
    "ssh.dev.azure.com",
    "sourceforge.net",
];

pub fn is_non_gitlab_host(host: &str) -> bool {
    NON_GITLAB_HOSTS.iter().any(|h| git::same_host(h, host))
}

/// Returns all unique candidate GitLab server remotes from a list of `(name, url)` git remotes,
/// skipping well-known non-GitLab hosts (GitHub, Gitee, Bitbucket, etc.).
/// Each item is `(remote_name, parsed_remote, is_ssh)`.
pub fn candidate_project_remotes(
    remotes: &[(String, String)],
) -> Vec<(String, RemoteProject, bool)> {
    let mut out: Vec<(String, RemoteProject, bool)> = Vec::new();
    for (name, url) in remotes {
        let Some(parsed) = git::parse_remote(url) else {
            continue;
        };
        if is_non_gitlab_host(&parsed.host) {
            continue;
        }
        let is_ssh = git::is_ssh_remote(url);
        if out.iter().any(|(_, existing, _)| {
            if is_ssh {
                git::same_host(&existing.host, &parsed.host)
            } else {
                git::same_origin(&existing.web, &parsed.web)
            }
        }) {
            continue;
        }
        out.push((name.clone(), parsed, is_ssh));
    }
    // Prefer hosts containing "gitlab", then "origin"
    out.sort_by_key(|(name, parsed, _)| {
        let has_gitlab = !parsed.host.contains("gitlab");
        let not_origin = name != "origin";
        (has_gitlab, not_origin)
    });
    out
}

/// Detects an unconfigured Git remote that is likely a self-managed GitLab server.
/// Skips well-known non-GitLab public hosts and origins already configured with a ready token.
pub fn detect_unconfigured_remote(
    remotes: &[(String, String)],
) -> Option<(String, RemoteProject)> {
    let configured = all_servers().unwrap_or_default();
    for (name, parsed, is_ssh) in candidate_project_remotes(remotes) {
        let already_configured = if is_ssh {
            configured
                .iter()
                .any(|s| s.token_ready() && git::same_host(&s.remote.host, &parsed.host))
        } else {
            configured
                .iter()
                .any(|s| s.token_ready() && git::same_origin(&s.remote.web, &parsed.web))
        };
        if !already_configured {
            return Some((name, parsed));
        }
    }
    None
}

pub fn is_autoconfig_dismissed(host: &str) -> bool {
    let key = format!("dismiss-autoconfig:{}", host.to_ascii_lowercase());
    host::storage::get(&key)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true")
}

pub fn dismiss_autoconfig(host: &str) {
    let key = format!("dismiss-autoconfig:{}", host.to_ascii_lowercase());
    let _ = host::storage::set(&key, "true");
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
