//! Git remote URLs and the GitLab web links built from them.

/// A GitLab project named by a git remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteProject {
    pub host: String,
    pub project: String,
    /// `https://host` or `http://host`, without a trailing slash.
    pub web: String,
}

/// `https://host[:port]`, `http://host[:port]`, `git@host:group/repo.git`, or `ssh://git@host:2222/group/repo.git`.
pub fn parse_remote(url: &str) -> Option<RemoteProject> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    if !url.contains("://")
        && let Some((user, rest)) = url.split_once('@')
        && !user.is_empty()
        && !user.contains('/')
        && !user.contains(char::is_whitespace)
        && let Some((host, path)) = rest.split_once(':')
    {
        return project(host, path, "https");
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" && scheme_lower != "ssh" {
        return None;
    }
    let rest = rest.split('@').next_back()?;
    let (hostport, path) = rest.split_once('/')?;
    if scheme_lower == "ssh" {
        let host = hostport.split(':').next()?;
        return project(host, path, "https");
    }
    let (_, host, web) = normalize_origin(&format!("{scheme_lower}://{hostport}"))?;
    let path = path.trim().trim_matches('/');
    if path.is_empty() || path.contains(' ') {
        return None;
    }
    Some(RemoteProject {
        host,
        project: path.to_owned(),
        web,
    })
}

pub fn is_ssh_remote(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.to_ascii_lowercase().starts_with("ssh://")
        || (!trimmed.contains("://")
            && trimmed
                .split_once('@')
                .is_some_and(|(u, r)| !u.is_empty() && !u.contains('/') && r.contains(':')))
}

fn project(host: &str, path: &str, scheme: &str) -> Option<RemoteProject> {
    let host = host.trim().trim_end_matches('.');
    let path = path.trim().trim_matches('/');
    if host.is_empty() || path.is_empty() || path.contains(' ') || host.contains('/') {
        return None;
    }
    Some(RemoteProject {
        host: host.to_ascii_lowercase(),
        project: path.to_owned(),
        web: format!("{scheme}://{host}"),
    })
}

/// A branch or tag name that can be passed to git as one argument.
pub fn safe_ref(name: &str) -> bool {
    
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.contains("//")
        && !name.contains("..")
        && !name.contains('@')
        && !name.contains('\\')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

/// `web/group/sub/repo/-/commit/<sha>`
pub fn commit_url(web: &str, project: &str, hash: &str) -> String {
    format!("{web}/{project}/-/commit/{}", encode_component(hash))
}

/// `web/group/sub/repo/-/tree/<branch>`
pub fn branch_url(web: &str, project: &str, branch: &str) -> String {
    format!("{web}/{project}/-/tree/{}", encode_component(branch))
}

/// Parses a GitLab merge request web URL such as
/// `https://gitlab.example.com/group/sub/repo/-/merge_requests/42` (ignoring fragments/query).
pub fn parse_mr_url(url: &str) -> Option<(RemoteProject, u64)> {
    let trimmed = url.trim().split(['#', '?']).next()?;
    let (scheme, rest) = trimmed.split_once("://")?;
    let (hostport, path) = rest.split_once('/')?;
    let (_, host, web) = normalize_origin(&format!("{scheme}://{hostport}"))?;
    let (proj_path, mr_part) = path.split_once("/-/merge_requests/")?;
    let iid_str = mr_part.split('/').next()?;
    let iid = iid_str.parse::<u64>().ok()?;
    let proj_path = proj_path.trim_matches('/');
    if proj_path.is_empty() {
        return None;
    }
    Some((
        RemoteProject {
            host,
            project: proj_path.to_owned(),
            web,
        },
        iid,
    ))
}

/// Extracts an MR iid from common branch naming patterns (`mr-123`, `mr/123`, `merge-requests/123`).
pub fn mr_iid_from_branch(branch: &str) -> Option<u64> {
    let lower = branch.to_ascii_lowercase();
    for prefix in ["mr-", "mr/", "merge-requests/", "refs/merge-requests/"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(iid) = digits.parse::<u64>()
                && iid > 0
            {
                return Some(iid);
            }
        }
    }
    None
}

/// `web/group/sub/repo/-/blob/rev/path#L3-L5`, or `/-/tree/` for a directory.
/// Lines are 1-based; `end` equal to `start` is one line. A directory has no line anchor.
pub fn file_url(
    web: &str,
    project: &str,
    rev: &str,
    file: &str,
    start_line: Option<u32>,
    end_line: Option<u32>,
    directory: bool,
) -> String {
    let file = file.trim_matches('/');
    let path = file
        .split('/')
        .filter(|s| !s.is_empty())
        .map(encode_component)
        .collect::<Vec<_>>()
        .join("/");
    let kind = if directory { "tree" } else { "blob" };
    let mut url = if path.is_empty() {
        format!("{web}/{project}/-/{kind}/{}", encode_component(rev))
    } else {
        format!(
            "{web}/{project}/-/{kind}/{}/{}",
            encode_component(rev),
            path
        )
    };
    if !directory
        && let Some(start) = start_line {
            let end = end_line.unwrap_or(start).max(start);
            if end == start {
                url.push_str(&format!("#L{start}"));
            } else {
                url.push_str(&format!("#L{start}-{end}"));
            }
        }
    url
}

/// A remote name git can take as one argument.
pub fn safe_remote(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A branch or commit GitLab can show. Rejects values that would escape the path.
pub fn link_rev(branch: Option<&str>, commit: Option<&str>) -> Option<String> {
    if let Some(branch) = branch.map(str::trim).filter(|b| linkable(b)) {
        return Some(branch.to_owned());
    }
    commit
        .map(str::trim)
        .filter(|c| linkable(c))
        .map(str::to_owned)
}

fn linkable(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.contains("//")
        && !name.contains("..")
        && !name.contains('\\')
        && !name.contains(' ')
        && !name.contains('#')
        && !name.contains('?')
}

pub fn encode_project(path: &str) -> String {
    path.split('/')
        .map(encode_component)
        .collect::<Vec<_>>()
        .join("%2F")
}

pub fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parses and normalizes an `http://` or `https://` origin into
/// `(scheme, lowercase_host, canonical_origin)` where default ports (`:443` for https,
/// `:80` for http) are omitted and non-default ports are preserved.
pub fn normalize_origin(raw: &str) -> Option<(String, String, String)> {
    let raw = raw.trim().trim_end_matches('/');
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('@')
        || rest.contains('?')
        || rest.contains('#')
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (host_raw, port_raw) = if let Some(after_open) = rest.strip_prefix('[') {
        let (addr, tail) = after_open.split_once(']')?;
        let host_bracketed = format!("[{}]", addr.to_ascii_lowercase());
        if tail.is_empty() {
            (host_bracketed, None)
        } else if let Some(port_str) = tail.strip_prefix(':') {
            (host_bracketed, Some(port_str))
        } else {
            return None;
        }
    } else if let Some((h, p)) = rest.rsplit_once(':') {
        if h.contains(':') {
            return None;
        }
        (h.trim_end_matches('.').to_ascii_lowercase(), Some(p))
    } else {
        (rest.trim_end_matches('.').to_ascii_lowercase(), None)
    };
    if host_raw.is_empty() || host_raw == "[]" {
        return None;
    }
    let port = match port_raw {
        None => None,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let num: u16 = p.parse().ok()?;
            if num == 0 {
                return None;
            }
            if (scheme == "https" && num == 443) || (scheme == "http" && num == 80) {
                None
            } else {
                Some(num)
            }
        }
    };
    let canonical = match port {
        Some(p) => format!("{scheme}://{host_raw}:{p}"),
        None => format!("{scheme}://{host_raw}"),
    };
    Some((scheme, host_raw, canonical))
}

/// Returns `(scheme, host[:non-default-port])` for a canonical origin URL.
pub fn origin_scheme_and_authority(web: &str) -> Option<(String, String)> {
    let (scheme, _, canonical) = normalize_origin(web)?;
    let authority = canonical.strip_prefix(&format!("{scheme}://"))?.to_owned();
    Some((scheme, authority))
}

/// Exact origin equality (scheme, host, and port — treating default ports 443/80 as implicit).
pub fn same_origin(a: &str, b: &str) -> bool {
    matches!(
        (normalize_origin(a), normalize_origin(b)),
        (Some((_, _, ca)), Some((_, _, cb))) if ca == cb
    )
}

/// Returns `true` only when `web` is a valid canonical `https://` origin.
pub fn is_https_origin(web: &str) -> bool {
    matches!(normalize_origin(web), Some((scheme, _, _)) if scheme == "https")
}

/// Suggests the `https://` equivalent for a plain `http://` origin when prompting the user.
pub fn suggest_https_origin(web: &str) -> String {
    if let Some((_, authority)) = origin_scheme_and_authority(web) {
        format!("https://{authority}")
    } else if let Some(rest) = web.trim().strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        web.trim().to_owned()
    }
}

/// The configured server, or gitlab.com when the setting is empty.
pub fn server_from_setting(raw: Option<&str>) -> Result<RemoteProject, String> {
    let raw = raw.unwrap_or("").trim().trim_end_matches('/');
    if raw.is_empty() {
        return Ok(RemoteProject {
            host: "gitlab.com".into(),
            project: String::new(),
            web: "https://gitlab.com".into(),
        });
    }
    let (scheme, rest) = raw
        .split_once("://")
        .ok_or_else(|| "GitLab server must be an http or https URL".to_owned())?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err("GitLab server must be an http or https URL".into());
    }
    if rest.is_empty() || rest.contains('/') || rest.contains('@') || rest.contains(' ') {
        return Err("GitLab server must be a host, without a path or credentials".into());
    }
    let (_, host, web) = normalize_origin(raw)
        .ok_or_else(|| "GitLab server must name a valid host and optional port".to_owned())?;
    Ok(RemoteProject {
        host,
        project: String::new(),
        web,
    })
}

pub fn same_host(server: &str, remote: &str) -> bool {
    server.eq_ignore_ascii_case(remote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_https_ssh_and_scp() {
        let https = parse_remote("https://gitlab.example.com/group/sub/app.git").unwrap();
        assert_eq!(https.host, "gitlab.example.com");
        assert_eq!(https.project, "group/sub/app");
        assert_eq!(https.web, "https://gitlab.example.com");

        let ssh = parse_remote("ssh://git@gitlab.example.com:2222/group/sub/app.git").unwrap();
        assert_eq!(
            (ssh.host.as_str(), ssh.project.as_str(), ssh.web.as_str()),
            (
                "gitlab.example.com",
                "group/sub/app",
                "https://gitlab.example.com"
            )
        );

        let scp = parse_remote("git@gitlab.com:acme/app.git").unwrap();
        assert_eq!(scp.project, "acme/app");
        assert_eq!(
            parse_remote("https://gitlab.example.com/group/app.git/")
                .unwrap()
                .project,
            "group/app"
        );
        assert!(parse_remote("https://github.com").is_none());
    }

    #[test]
    fn file_link_uses_gitlab_routes_and_encodes() {
        let url = file_url(
            "https://gitlab.example.com",
            "group/sub/app",
            "abc123",
            "docs/中文.md",
            Some(1),
            Some(3),
            false,
        );
        assert_eq!(
            url,
            "https://gitlab.example.com/group/sub/app/-/blob/abc123/docs/%E4%B8%AD%E6%96%87.md#L1-3"
        );
        assert_eq!(
            file_url(
                "https://gitlab.com",
                "g/r",
                "main",
                "a.ts",
                Some(5),
                Some(5),
                false
            ),
            "https://gitlab.com/g/r/-/blob/main/a.ts#L5"
        );
        assert_eq!(
            file_url("https://gitlab.com", "g/r", "main", "src", None, None, true),
            "https://gitlab.com/g/r/-/tree/main/src"
        );
    }

    #[test]
    fn refs_and_servers() {
        assert!(safe_ref("feature/one"));
        assert!(!safe_ref("-x") && !safe_ref("a..b") && !safe_ref("a b") && !safe_ref(""));
        assert!(safe_remote("origin"));
        assert!(!safe_remote("-o") && !safe_remote("a/b"));
        assert_eq!(
            link_rev(Some("feature/one"), Some("abc")).as_deref(),
            Some("feature/one")
        );
        assert_eq!(link_rev(Some("a..b"), Some("abc")).as_deref(), Some("abc"));
        assert!(link_rev(Some("a b"), Some("a b")).is_none());
        assert_eq!(server_from_setting(None).unwrap().web, "https://gitlab.com");
        assert_eq!(
            server_from_setting(Some(" https://GitLab.Example.com/ "))
                .unwrap()
                .host,
            "gitlab.example.com"
        );
        assert!(server_from_setting(Some("gitlab.example.com")).is_err());
        assert!(server_from_setting(Some("https://gitlab.example.com/extra")).is_err());
        assert!(same_origin("https://gitlab.com:443", "https://GITLAB.COM"));
        assert!(same_origin("http://git.local:80", "http://git.local"));
        assert!(!same_origin("http://gitlab.com", "https://gitlab.com"));
        assert!(!same_origin("https://git.local:8443", "https://git.local"));
        let port_remote = parse_remote("https://git.local:8443/team/app.git").unwrap();
        assert_eq!(port_remote.web, "https://git.local:8443");
        assert_eq!(port_remote.host, "git.local");
    }
}
