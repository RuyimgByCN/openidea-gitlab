//! Editor-integrated GitLab intelligence:
//! - `.gitlab-ci.yml` job detection for `HoverActions`
//! - GitLab CI Lint diagnostics (`diagnostics.publish`)
//! - `#123` / `!45` reference & active MR review comment `ActionableDecoration`s

use openidea_plugin::{
    ActionableDecoration, CardAction, Diagnostic, HoverAction, Position, Range, Severity,
};

use crate::api::{CiLintResult, Discussion};

pub const REF_DECORATION_SET: &str = "gitlab-refs";
pub const MR_COMMENT_DECORATION_SET: &str = "gitlab-mr-comments";

const CI_RESERVED_KEYS: &[&str] = &[
    "stages",
    "variables",
    "default",
    "include",
    "workflow",
    "image",
    "services",
    "before_script",
    "after_script",
    "cache",
    "spec",
];

pub fn is_gitlab_ci_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name == ".gitlab-ci.yml" || name == ".gitlab-ci.yaml"
}

/// Finds top-level job definitions `(job_name, start_line, end_line)` in a `.gitlab-ci.yml`.
pub fn parse_ci_jobs(text: &str) -> Vec<(String, u32, u32)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut top_keys: Vec<(String, u32)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.is_empty() || line.starts_with(' ') || line.starts_with('\t') || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, _)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().trim_matches('"').trim_matches('\'');
        if key.is_empty() || key.starts_with('.') {
            continue;
        }
        top_keys.push((key.to_owned(), idx as u32));
    }
    let mut jobs = Vec::new();
    for (i, (key, start)) in top_keys.iter().enumerate() {
        if CI_RESERVED_KEYS.contains(&key.as_str()) {
            continue;
        }
        let next_start = top_keys
            .get(i + 1)
            .map(|(_, line)| line.saturating_sub(1))
            .unwrap_or_else(|| lines.len().saturating_sub(1) as u32);
        jobs.push((key.clone(), *start, next_start.max(*start)));
    }
    jobs
}

/// Builds left-edge `HoverAction` buttons for each job in `.gitlab-ci.yml`.
pub fn ci_hover_actions(path: &str, text: &str) -> Vec<HoverAction> {
    if !is_gitlab_ci_path(path) {
        return Vec::new();
    }
    let mut actions = Vec::new();
    for (job, start, end) in parse_ci_jobs(text) {
        actions.push(HoverAction {
            line: start,
            start_line: start,
            end_line: end,
            icon: Some("run".into()),
            label: format!("CI: {job}"),
            tooltip: Some(format!("View latest GitLab CI log for '{job}'")),
            command: "view-latest-job-log".into(),
            argument: Some(job),
        });
    }
    actions
}

/// Converts a GitLab CI Lint result into IDE `Diagnostic`s on `.gitlab-ci.yml`.
pub fn ci_lint_to_diagnostics(text: &str, result: &CiLintResult) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let jobs = parse_ci_jobs(text);
    for err in &result.errors {
        let line = guess_line_for_message(err, &jobs);
        let range = Range::new(Position::new(line, 0), Position::new(line, 120));
        out.push(Diagnostic {
            range,
            severity: Severity::Error,
            message: err.clone(),
            code: Some("gitlab-ci-lint".into()),
            source: Some("GitLab CI Lint".into()),
            unnecessary: false,
            deprecated: false,
            related: Vec::new(),
        });
    }
    for warn in &result.warnings {
        let line = guess_line_for_message(warn, &jobs);
        let range = Range::new(Position::new(line, 0), Position::new(line, 120));
        out.push(Diagnostic {
            range,
            severity: Severity::Warning,
            message: warn.clone(),
            code: Some("gitlab-ci-lint".into()),
            source: Some("GitLab CI Lint".into()),
            unnecessary: false,
            deprecated: false,
            related: Vec::new(),
        });
    }
    out
}

fn guess_line_for_message(message: &str, jobs: &[(String, u32, u32)]) -> u32 {
    for (job, line, _) in jobs {
        if message.contains(&format!("jobs:{job}"))
            || message.contains(&format!("`{job}`"))
            || message.starts_with(&format!("{job}:"))
        {
            return *line;
        }
    }
    0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    Issue,
    MergeRequest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitlabRef {
    pub kind: RefKind,
    pub iid: u64,
    pub range: Range,
}

/// Scans comment/markdown lines for `#123` (Issue) and `!45` (MR) references.
pub fn find_gitlab_refs(text: &str, limit: usize) -> Vec<GitlabRef> {
    let mut refs = Vec::new();
    for (line_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let is_comment_or_doc = trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with('*')
            || trimmed.starts_with("/*")
            || trimmed.starts_with("--")
            || trimmed.starts_with('>')
            || trimmed.starts_with('-')
            || line.contains("TODO")
            || line.contains("FIXME")
            || line.contains("Closes")
            || line.contains("Fixes");
        if !is_comment_or_doc {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() && refs.len() < limit {
            let b = bytes[i];
            if b == b'#' || b == b'!' {
                let prev_ok = i == 0
                    || matches!(
                        bytes[i - 1],
                        b' ' | b'\t' | b'(' | b'[' | b':' | b',' | b'/'
                    );
                if prev_ok {
                    let start = i;
                    let mut j = i + 1;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    let next_ok = j == bytes.len()
                        || !bytes[j].is_ascii_alphanumeric();
                    if j > i + 1 && next_ok
                        && let Ok(iid) = line[i + 1..j].parse::<u64>()
                            && iid > 0
                        {
                            let kind = if b == b'#' {
                                RefKind::Issue
                            } else {
                                RefKind::MergeRequest
                            };
                            refs.push(GitlabRef {
                                kind,
                                iid,
                                range: Range::new(
                                    Position::new(line_idx as u32, start as u32),
                                    Position::new(line_idx as u32, j as u32),
                                ),
                            });
                            i = j;
                            continue;
                        }
                }
            }
            i += 1;
        }
        if refs.len() >= limit {
            break;
        }
    }
    refs
}

/// Builds actionable hover decorations for `#123` / `!45` references in an open editor.
pub fn ref_decorations(
    web_base: &str,
    project_path: &str,
    text: &str,
) -> Vec<ActionableDecoration> {
    find_gitlab_refs(text, 40)
        .into_iter()
        .map(|r| {
            let (label, url, detail_cmd, detail_arg) = match r.kind {
                RefKind::Issue => (
                    format!("GitLab Issue #{}", r.iid),
                    format!("{web_base}/{project_path}/-/issues/{}", r.iid),
                    "open-issue-detail",
                    format!("issue:{}", r.iid),
                ),
                RefKind::MergeRequest => (
                    format!("GitLab Merge Request !{}", r.iid),
                    format!("{web_base}/{project_path}/-/merge_requests/{}", r.iid),
                    "open-merge-request-detail",
                    format!("mr:{}", r.iid),
                ),
            };
            ActionableDecoration {
                range: r.range,
                style: "underline".into(),
                hover: Some(label.clone()),
                after: None,
                markdown_hover: Some(format!("**{label}**\n\n`{project_path}`")),
                colors: None,
                actions: vec![
                    CardAction {
                        icon: None,
                        label: "Open Detail".into(),
                        tooltip: Some(label.clone()),
                        command: detail_cmd.into(),
                        argument: Some(detail_arg),
                    },
                    CardAction {
                        icon: None,
                        label: "Open on GitLab".into(),
                        tooltip: Some(url.clone()),
                        command: "open-external-url".into(),
                        argument: Some(url),
                    },
                ],
            }
        })
        .collect()
}

/// Builds inline actionable decorations on a local file for unresolved MR review discussions.
pub fn mr_comment_decorations(
    mr_iid: u64,
    relative_path: &str,
    discussions: &[Discussion],
) -> Vec<ActionableDecoration> {
    let mut out = Vec::new();
    for disc in discussions {
        let Some(first) = disc.notes.first() else {
            continue;
        };
        let Some(pos) = &first.position else {
            continue;
        };
        let matches = pos.new_path.as_deref() == Some(relative_path);
        let Some(line_1based) = pos.new_line else {
            continue;
        };
        if !matches {
            continue;
        }
        let resolvable = disc.notes.iter().any(|n| n.resolvable);
        let resolved = resolvable && disc.notes.iter().filter(|n| n.resolvable).all(|n| n.resolved);
        if resolved {
            continue;
        }
        let line = line_1based.saturating_sub(1);
        let preview = first.body.lines().next().unwrap_or("").trim();
        let short_preview: String = preview.chars().take(60).collect();
        let md = disc
            .notes
            .iter()
            .filter(|n| !n.system)
            .map(|n| format!("**{}**: {}", n.author, n.body))
            .collect::<Vec<_>>()
            .join("\n\n---\n\n");
        out.push(ActionableDecoration {
            range: Range::new(Position::new(line, 0), Position::new(line, 1)),
            style: "info".into(),
            hover: Some(format!("MR !{mr_iid}: {short_preview}")),
            after: Some(format!("  💬 {}: {short_preview}", first.author)),
            markdown_hover: Some(format!("### MR !{mr_iid} Review Comment\n\n{md}")),
            colors: None,
            actions: vec![CardAction {
                icon: Some("diff".into()),
                label: "Open in Review Diff".into(),
                tooltip: Some(format!("Jump to {relative_path}:{line_1based} in MR !{mr_iid}")),
                command: "review-merge-request".into(),
                argument: Some(format!("mr:{mr_iid}")),
            }],
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gitlab_ci_jobs_and_skips_reserved_keys() {
        let yaml = r#"
stages:
  - build
  - test

variables:
  RUST_BACKTRACE: "1"

.template:
  image: rust:latest

build_app:
  stage: build
  script:
    - cargo build

test_app:
  stage: test
  script:
    - cargo test
"#;
        let jobs = parse_ci_jobs(yaml);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].0, "build_app");
        assert_eq!(jobs[1].0, "test_app");
        let actions = ci_hover_actions("/repo/.gitlab-ci.yml", yaml);
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].command, "view-latest-job-log");
        assert_eq!(actions[0].argument.as_deref(), Some("build_app"));
    }

    #[test]
    fn finds_gitlab_issue_and_mr_refs_in_comments() {
        let code = r##"
// TODO: fix #42 and follow up on !17
let color = "#ff00aa";
let not_ref = foo#99;
"##;
        let refs = find_gitlab_refs(code, 20);
        assert_eq!(refs.len(), 2);
        assert_eq!((refs[0].kind, refs[0].iid), (RefKind::Issue, 42));
        assert_eq!((refs[1].kind, refs[1].iid), (RefKind::MergeRequest, 17));
    }
}
