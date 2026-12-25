//! Editor-integrated GitLab intelligence:
//! - `.gitlab-ci.yml` job detection for `HoverActions`
//! - GitLab CI Lint diagnostics (`diagnostics.publish`)
//! - `#123` / `!45` reference & active MR review comment `ActionableDecoration`s

use openidea_plugin::hover::Hover;
use openidea_plugin::providers::{CompletionItem, CompletionKind};
use openidea_plugin::{
    ActionableDecoration, CardAction, Diagnostic, HoverAction, Location, Position, Range, Severity,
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

const CI_KEYWORDS: &[(&str, &str, &str)] = &[
    ("stages", "stages:\n  - build\n  - test\n", "Ordered list of pipeline stages."),
    ("stage", "stage: ", "Stage this job belongs to (must match `stages`)."),
    ("image", "image: ", "Docker image used to run the job."),
    ("services", "services:\n  - ", "Additional Docker services linked to the job container."),
    ("before_script", "before_script:\n  - ", "Commands executed before the job's `script`."),
    ("script", "script:\n  - ", "Shell commands executed by the GitLab Runner."),
    ("after_script", "after_script:\n  - ", "Commands executed after `script` (even on failure)."),
    ("rules", "rules:\n  - if: '$CI_PIPELINE_SOURCE == \"merge_request_event\"'\n", "Conditional rules controlling when a job is added to a pipeline."),
    ("needs", "needs:\n  - ", "DAG dependencies: start this job as soon as listed jobs finish."),
    ("extends", "extends: ", "Inherit configuration from one or more hidden `.template` jobs."),
    ("artifacts", "artifacts:\n  paths:\n    - ", "Files/directories saved from the job and passed to later stages."),
    ("cache", "cache:\n  key: $CI_COMMIT_REF_SLUG\n  paths:\n    - ", "Files cached between subsequent pipeline runs."),
    ("variables", "variables:\n  ", "Key-value environment variables for the pipeline or job."),
    ("include", "include:\n  - local: ", "Include external or local YAML configuration files."),
    ("workflow", "workflow:\n  rules:\n    - ", "Control when entire pipelines are created."),
    ("environment", "environment:\n  name: ", "Deployment environment name and URL tracked by GitLab."),
    ("allow_failure", "allow_failure: true", "Allow a job to fail without failing the pipeline."),
    ("when", "when: on_success", "When to run: `on_success`, `manual`, `always`, `on_failure`, `delayed`, `never`."),
    ("retry", "retry: 2", "Automatically retry a failed job up to N times."),
    ("timeout", "timeout: 30m", "Maximum job execution duration."),
    ("tags", "tags:\n  - ", "Select specific GitLab Runners matching these tags."),
    ("trigger", "trigger:\n  include: ", "Trigger a downstream or child pipeline."),
    ("parallel", "parallel: ", "Run multiple parallel instances or a matrix of this job."),
    ("only", "only:\n  - ", "Legacy ref filter (prefer `rules` for new pipelines)."),
    ("except", "except:\n  - ", "Legacy ref exclusion (prefer `rules` for new pipelines)."),
];

const CI_PREDEFINED_VARS: &[(&str, &str)] = &[
    ("CI_COMMIT_SHA", "Full 40-character commit SHA being built."),
    ("CI_COMMIT_SHORT_SHA", "First 8 characters of `CI_COMMIT_SHA`."),
    ("CI_COMMIT_BRANCH", "Commit branch name (present on branch pipelines, not tags or MR pipelines)."),
    ("CI_COMMIT_TAG", "Commit tag name (present only on tag pipelines)."),
    ("CI_COMMIT_REF_NAME", "Branch or tag name for which the project is built."),
    ("CI_COMMIT_REF_SLUG", "URL/DNS-safe lowercase slug of `CI_COMMIT_REF_NAME`."),
    ("CI_DEFAULT_BRANCH", "Default branch name of the project (e.g. `main`)."),
    ("CI_PIPELINE_ID", "Instance-wide unique ID of the current pipeline."),
    ("CI_PIPELINE_IID", "Project-level internal ID of the current pipeline."),
    ("CI_PIPELINE_SOURCE", "How the pipeline was triggered (`push`, `merge_request_event`, `web`, `schedule`, `api`, `trigger`)."),
    ("CI_PIPELINE_URL", "Web URL of the current pipeline."),
    ("CI_PROJECT_ID", "Numeric ID of the current GitLab project."),
    ("CI_PROJECT_NAME", "Project name (repository folder name)."),
    ("CI_PROJECT_NAMESPACE", "Group or user namespace of the project."),
    ("CI_PROJECT_PATH", "Full namespace/project path (e.g. `group/sub/repo`)."),
    ("CI_PROJECT_URL", "HTTP(S) web URL of the project."),
    ("CI_MERGE_REQUEST_IID", "Project-level IID of the merge request (MR pipelines only)."),
    ("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME", "Source branch of the merge request."),
    ("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", "Target branch of the merge request."),
    ("CI_JOB_ID", "Unique numeric ID of the current job."),
    ("CI_JOB_NAME", "Name of the current job."),
    ("CI_JOB_STAGE", "Stage of the current job."),
    ("CI_JOB_TOKEN", "Short-lived token to authenticate with GitLab API/Registry during the job."),
    ("CI_REGISTRY", "Address of the project's Container Registry."),
    ("CI_REGISTRY_IMAGE", "Container Registry image path for the current project."),
    ("CI_SERVER_URL", "Base URL of the GitLab instance (`https://...`)."),
    ("GITLAB_USER_LOGIN", "Username of the user who triggered the pipeline."),
    ("GITLAB_USER_EMAIL", "Email of the user who triggered the pipeline."),
];

/// Parses all top-level keys (both jobs and `.hidden` templates) as `(name, line)`.
pub fn parse_ci_symbols(text: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with(' ') || line.starts_with('\t') || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, _)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().trim_matches('"').trim_matches('\'');
        if key.is_empty() || CI_RESERVED_KEYS.contains(&key) {
            continue;
        }
        out.push((key.to_owned(), idx as u32));
    }
    out
}

/// Parses stage names listed under the top-level `stages:` key.
pub fn parse_ci_stages(text: &str) -> Vec<String> {
    let mut stages = Vec::new();
    let mut in_stages = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            in_stages = trimmed == "stages:" || trimmed.starts_with("stages:");
            if in_stages && let Some((_, rest)) = trimmed.split_once('[') {
                let inner = rest.split(']').next().unwrap_or("");
                for item in inner.split(',') {
                    let s = item.trim().trim_matches('"').trim_matches('\'');
                    if !s.is_empty() {
                        stages.push(s.to_owned());
                    }
                }
                in_stages = false;
            }
            continue;
        }
        if in_stages && let Some(item) = trimmed.strip_prefix('-') {
            let s = item.trim().trim_matches('"').trim_matches('\'');
            if !s.is_empty() {
                stages.push(s.to_owned());
            }
        }
    }
    stages
}

fn word_at(line: &str, col: usize) -> (&str, usize, usize) {
    let bytes = line.as_bytes();
    let col = col.min(bytes.len());
    let is_word = |b: u8| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'$' | b'/')
    };
    let mut start = col;
    while start > 0 && is_word(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = col;
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    (&line[start..end], start, end)
}

fn enclosing_list_key(lines: &[&str], line_idx: usize) -> Option<String> {
    let cur = lines.get(line_idx)?;
    let cur_indent = cur.len() - cur.trim_start_matches(' ').len();
    for prev in lines[..line_idx].iter().rev() {
        let trimmed = prev.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = prev.len() - prev.trim_start_matches(' ').len();
        if indent < cur_indent && let Some((k, _)) = trimmed.split_once(':') {
            return Some(k.trim().to_owned());
        }
    }
    None
}

/// Provides context-aware completions inside `.gitlab-ci.yml`.
pub fn ci_completions(path: &str, text: &str, pos: Position) -> Vec<CompletionItem> {
    if !is_gitlab_ci_path(path) {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let line = lines.get(pos.line as usize).copied().unwrap_or("");
    let col = (pos.character as usize).min(line.len());
    let before = &line[..col];
    let trimmed_before = before.trim_start();

    // 1. Predefined `$CI_*` / `$GITLAB_*` variables
    if let Some(dollar_idx) = before.rfind('$') {
        let prefix = &before[dollar_idx + 1..];
        let prefix = prefix.strip_prefix('{').unwrap_or(prefix);
        if prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return CI_PREDEFINED_VARS
                .iter()
                .filter(|(name, _)| prefix.is_empty() || name.starts_with(prefix))
                .map(|(name, doc)| CompletionItem {
                    label: format!("${name}"),
                    detail: Some((*doc).to_owned()),
                    kind: Some(CompletionKind::Variable),
                    insert_text: (*name).to_owned(),
                    snippet: false,
                    replace: None,
                    sort_text: None,
                    filter_text: Some((*name).to_owned()),
                    documentation: Some((*doc).to_owned()),
                    additional_edits: Vec::new(),
                })
                .collect();
        }
    }

    // 2. `stage:` value completion from declared `stages:`
    if trimmed_before.starts_with("stage:") {
        let stages = parse_ci_stages(text);
        if !stages.is_empty() {
            return stages
                .into_iter()
                .map(|s| CompletionItem {
                    label: s.clone(),
                    detail: Some("Declared pipeline stage".into()),
                    kind: Some(CompletionKind::EnumMember),
                    insert_text: s,
                    snippet: false,
                    replace: None,
                    sort_text: None,
                    filter_text: None,
                    documentation: None,
                    additional_edits: Vec::new(),
                })
                .collect();
        }
    }

    // 3. `extends:` / `needs:` job & template completion
    let list_key = enclosing_list_key(&lines, pos.line as usize);
    let wants_symbol = trimmed_before.starts_with("extends:")
        || trimmed_before.starts_with("needs:")
        || (trimmed_before.starts_with('-')
            && matches!(list_key.as_deref(), Some("extends") | Some("needs")));
    if wants_symbol {
        let templates_first = trimmed_before.starts_with("extends:")
            || list_key.as_deref() == Some("extends");
        return parse_ci_symbols(text)
            .into_iter()
            .map(|(sym, line_no)| {
                let is_tpl = sym.starts_with('.');
                CompletionItem {
                    label: sym.clone(),
                    detail: Some(format!(
                        "{} (line {})",
                        if is_tpl { "CI template" } else { "CI job" },
                        line_no + 1
                    )),
                    kind: Some(if is_tpl {
                        CompletionKind::Class
                    } else {
                        CompletionKind::Function
                    }),
                    insert_text: sym.clone(),
                    snippet: false,
                    replace: None,
                    sort_text: Some(format!(
                        "{}_{sym}",
                        if templates_first == is_tpl { "0" } else { "1" }
                    )),
                    filter_text: None,
                    documentation: None,
                    additional_edits: Vec::new(),
                }
            })
            .collect();
    }

    // 4. GitLab CI YAML keywords
    if !trimmed_before.contains(':') && !trimmed_before.starts_with('-') {
        return CI_KEYWORDS
            .iter()
            .filter(|(k, _, _)| trimmed_before.is_empty() || k.starts_with(trimmed_before))
            .map(|(k, insert, doc)| CompletionItem {
                label: (*k).to_owned(),
                detail: Some((*doc).to_owned()),
                kind: Some(CompletionKind::Keyword),
                insert_text: (*insert).to_owned(),
                snippet: false,
                replace: None,
                sort_text: None,
                filter_text: None,
                documentation: Some((*doc).to_owned()),
                additional_edits: Vec::new(),
            })
            .collect();
    }

    Vec::new()
}

/// Provides Markdown hover documentation for `.gitlab-ci.yml` keywords, `$CI_*` variables,
/// and referenced local jobs / `.templates`.
pub fn ci_hover(path: &str, text: &str, pos: Position) -> Option<Hover> {
    if !is_gitlab_ci_path(path) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let line = lines.get(pos.line as usize).copied()?;
    let (word, start, end) = word_at(line, pos.character as usize);
    if word.is_empty() {
        return None;
    }
    let range = Range::new(
        Position::new(pos.line, start as u32),
        Position::new(pos.line, end as u32),
    );
    let clean_var = word.trim_start_matches('$').trim_matches(['{', '}']);
    if let Some((name, doc)) = CI_PREDEFINED_VARS.iter().find(|(n, _)| *n == clean_var) {
        return Some(Hover::new(format!("**GitLab CI Variable** `${name}`\n\n{doc}")).range(range));
    }
    let clean_key = word.trim_end_matches(':');
    if let Some((kw, _, doc)) = CI_KEYWORDS.iter().find(|(k, _, _)| *k == clean_key) {
        return Some(Hover::new(format!("**GitLab CI Keyword** `{kw}`\n\n{doc}")).range(range));
    }
    let clean_sym = word.trim_matches(['"', '\'', ',']);
    if let Some((sym, def_line)) = parse_ci_symbols(text)
        .into_iter()
        .find(|(s, _)| s == clean_sym)
        && def_line != pos.line
    {
        let preview: String = lines
            .iter()
            .skip(def_line as usize)
            .take(6)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        return Some(
            Hover::new(format!(
                "**GitLab CI `{sym}`** (line {})\n\n```yaml\n{preview}\n```",
                def_line + 1
            ))
            .range(range),
        );
    }
    None
}

/// Resolves Go-to-Definition in `.gitlab-ci.yml` for:
/// - Job / `.template` references in `extends:` or `needs:`
/// - Local YAML paths in `include: local:`
pub fn ci_definition(path: &str, text: &str, pos: Position) -> Vec<Location> {
    if !is_gitlab_ci_path(path) {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let Some(line) = lines.get(pos.line as usize).copied() else {
        return Vec::new();
    };
    let trimmed = line.trim();

    // 1. `include: local: path/to/file.yml`
    if let Some(after_local) = trimmed
        .strip_prefix("- local:")
        .or_else(|| trimmed.strip_prefix("local:"))
    {
        let target = after_local
            .trim()
            .trim_matches(['"', '\''])
            .trim_start_matches('/');
        if !target.is_empty() && !target.contains("..") {
            let resolved = if let Some((dir, _)) = path.rsplit_once('/') {
                format!("{dir}/{target}")
            } else {
                target.to_owned()
            };
            return vec![Location {
                path: resolved,
                range: Range::new(Position::new(0, 0), Position::new(0, 0)),
            }];
        }
    }

    // 2. Job / `.template` reference in same `.gitlab-ci.yml`
    let (word, _, _) = word_at(line, pos.character as usize);
    let clean = word.trim_matches(['"', '\'', ',', '[', ']']);
    if !clean.is_empty()
        && let Some((_, def_line)) = parse_ci_symbols(text)
            .into_iter()
            .find(|(s, _)| s == clean)
        && def_line != pos.line
    {
        return vec![Location {
            path: path.to_owned(),
            range: Range::new(Position::new(def_line, 0), Position::new(def_line, clean.len() as u32)),
        }];
    }
    Vec::new()
}

/// Parses a GitLab `CODEOWNERS` file and returns deduplicated `@username` owners matching any
/// of `changed_paths` (without the leading `@`).
pub fn parse_codeowners(content: &str, changed_paths: &[String]) -> Vec<String> {
    let mut rules: Vec<(String, Vec<String>)> = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') || line.starts_with("^[") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(pattern) = parts.next() else {
            continue;
        };
        let owners: Vec<String> = parts
            .filter_map(|tok| tok.strip_prefix('@'))
            .filter(|u| !u.is_empty() && !u.contains('/'))
            .map(str::to_owned)
            .collect();
        if !owners.is_empty() {
            rules.push((pattern.to_owned(), owners));
        }
    }
    let mut matched = Vec::new();
    for path in changed_paths {
        let clean_path = path.trim_start_matches('/');
        // GitLab CODEOWNERS: last matching rule wins for a given path
        let mut winner: Option<&[String]> = None;
        for (pat, owners) in &rules {
            if codeowners_match(pat, clean_path) {
                winner = Some(owners.as_slice());
            }
        }
        if let Some(owners) = winner {
            for owner in owners {
                if !matched.iter().any(|m: &String| m.eq_ignore_ascii_case(owner)) {
                    matched.push(owner.clone());
                }
            }
        }
    }
    matched
}

fn codeowners_match(pattern: &str, path: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let anchored = pattern.starts_with('/');
    let pat = pattern.trim_start_matches('/');
    if let Some(dir) = pat.strip_suffix('/') {
        return path.starts_with(&format!("{dir}/"))
            || (!anchored && path.contains(&format!("/{dir}/")));
    }
    if let Some(ext) = pat.strip_prefix("*.") {
        return path.ends_with(&format!(".{ext}"));
    }
    if let Some(prefix) = pat.strip_suffix("/**") {
        return path == prefix || path.starts_with(&format!("{prefix}/"));
    }
    if let Some(prefix) = pat.strip_suffix('*') {
        return path.starts_with(prefix)
            || (!anchored && path.rsplit('/').next().is_some_and(|f| f.starts_with(prefix)));
    }
    path == pat || (!anchored && path.ends_with(&format!("/{pat}")))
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

    #[test]
    fn ci_completions_hover_and_definition_work() {
        let yaml = "\
stages:
  - build
  - test

include:
  - local: 'ci/common.yml'

.rust_base:
  image: rust:latest

build_app:
  stage: build
  extends: .rust_base
  script:
    - echo $CI_COMMIT_SHA
";
        let var_items = ci_completions("/repo/.gitlab-ci.yml", yaml, Position::new(14, 15));
        assert!(var_items.iter().any(|i| i.label == "$CI_COMMIT_SHA"));

        let stage_items = ci_completions("/repo/.gitlab-ci.yml", yaml, Position::new(11, 9));
        assert!(stage_items.iter().any(|i| i.label == "build"));
        assert!(stage_items.iter().any(|i| i.label == "test"));

        let ext_items = ci_completions("/repo/.gitlab-ci.yml", yaml, Position::new(12, 11));
        assert!(ext_items.iter().any(|i| i.label == ".rust_base"));

        let hover = ci_hover("/repo/.gitlab-ci.yml", yaml, Position::new(14, 16)).unwrap();
        assert!(hover.markdown.contains("CI_COMMIT_SHA"));

        let def_tpl = ci_definition("/repo/.gitlab-ci.yml", yaml, Position::new(12, 14));
        assert_eq!(def_tpl.len(), 1);
        assert_eq!(def_tpl[0].range.start.line, 7);

        let def_inc = ci_definition("/repo/.gitlab-ci.yml", yaml, Position::new(5, 14));
        assert_eq!(def_inc.len(), 1);
        assert_eq!(def_inc[0].path, "/repo/ci/common.yml");
    }

    #[test]
    fn parses_gitlab_codeowners_rules() {
        let content = "\
# Default
* @lead
[Backend]
src/ @alice @bob
*.rs @rustacean
/docs/** @docs-team
";
        let owners = parse_codeowners(
            content,
            &["src/main.rs".into(), "docs/guide.md".into()],
        );
        assert_eq!(owners, vec!["rustacean".to_owned(), "docs-team".to_owned()]);
    }
}
