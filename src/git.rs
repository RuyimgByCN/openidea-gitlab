//! Git remote URLs and the GitLab web links built from them.

/// A GitLab project named by a git remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteProject {
    pub host: String,
    pub project: String,
    /// `https://host` or `http://host`, without a trailing slash.
    pub web: String,
}

/// `https://host`, `http://host`, `git@host:group/repo.git`, or `ssh://git@host:2222/group/repo.git`.
pub fn parse_remote(url: &str) -> Option<RemoteProject> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    if let Some(rest) = url.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        return project(host, path, "https");
    }
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "https" && scheme != "http" && scheme != "ssh" {
        return None;
    }
    let rest = rest.split('@').next_back()?;
    let (hostport, path) = rest.split_once('/')?;
    let host = hostport.split(':').next()?;
    let web_scheme = if scheme == "http" { "http" } else { "https" };
    project(host, path, web_scheme)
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
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let (hostport, path) = rest.split_once('/')?;
    let host = hostport.split(':').next()?.trim().to_ascii_lowercase();
    if host.is_empty() || hostport.contains('@') || hostport.contains(' ') {
        return None;
    }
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
            web: format!("{scheme}://{hostport}"),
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
    if scheme != "https" && scheme != "http" {
        return Err("GitLab server must be an http or https URL".into());
    }
    if rest.is_empty() || rest.contains('/') || rest.contains('@') || rest.contains(' ') {
        return Err("GitLab server must be a host, without a path or credentials".into());
    }
    let host = rest
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err("GitLab server must name a host".into());
    }
    Ok(RemoteProject {
        host,
        project: String::new(),
        web: format!("{scheme}://{rest}"),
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
    }
}
