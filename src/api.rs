//! GitLab REST v4 calls. Tokens stay in the IDE: requests use `{{secret:...}}`.

use openidea_plugin::HttpRequest;
use openidea_plugin::host;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::accounts::ResolvedServer;
use crate::git;

const PAGES: u32 = 5;
const PER_PAGE: u32 = 100;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub description: String,
    pub badge: String,
    pub https: String,
    pub ssh: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub id: u64,
    pub path: String,
    pub default_branch: String,
    pub web_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSummary {
    pub id: u64,
    pub username: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelInfo {
    pub name: String,
    pub color: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneInfo {
    pub id: u64,
    pub iid: u64,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRefs {
    pub base_sha: String,
    pub head_sha: String,
    pub start_sha: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub source: String,
    pub target: String,
    pub web_url: String,
    pub draft: bool,
    pub author: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub reviewers: Vec<String>,
    pub has_conflicts: bool,
    pub blocking_discussions_resolved: bool,
    pub detailed_merge_status: String,
    pub pipeline_status: Option<String>,
    pub diff_refs: Option<DiffRefs>,
    pub sha: String,
    pub updated_at: String,
}

impl MergeRequest {
    /// Human-readable merge readiness blockers (empty when ready to merge).
    pub fn blocking_reasons(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.state != "opened" {
            return out;
        }
        if self.draft {
            out.push("Draft".into());
        }
        if self.has_conflicts {
            out.push("Conflicts".into());
        }
        if !self.blocking_discussions_resolved {
            out.push("Unresolved discussions".into());
        }
        match self.pipeline_status.as_deref() {
            Some("failed") => out.push("CI failed".into()),
            Some("running" | "pending" | "created") => out.push("CI running".into()),
            _ => {}
        }
        match self.detailed_merge_status.as_str() {
            "not_approved" => out.push("Approvals required".into()),
            "need_rebase" => out.push("Rebase required".into()),
            "ci_must_pass" if !out.iter().any(|r| r.starts_with("CI")) => {
                out.push("CI must pass".into());
            }
            "discussions_not_resolved" if !out.iter().any(|r| r.contains("discussions")) => {
                out.push("Unresolved discussions".into());
            }
            "conflict" if !out.iter().any(|r| r == "Conflicts") => {
                out.push("Conflicts".into());
            }
            "draft_status" if !out.iter().any(|r| r == "Draft") => {
                out.push("Draft".into());
            }
            _ => {}
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCaseFailure {
    pub suite: String,
    pub classname: String,
    pub name: String,
    pub file: String,
    pub system_output: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReport {
    pub total_count: u64,
    pub success_count: u64,
    pub failed_count: u64,
    pub skipped_count: u64,
    pub error_count: u64,
    pub failures: Vec<TestCaseFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiVariable {
    pub key: String,
    pub environment_scope: String,
    pub protected: bool,
    pub masked: bool,
    pub variable_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedBranch {
    pub name: String,
    pub push_access: String,
    pub merge_access: String,
    pub allow_force_push: bool,
    pub code_owner_approval_required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiPage {
    pub slug: String,
    pub title: String,
    pub format: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MrChange {
    pub old_path: String,
    pub new_path: String,
    pub new_file: bool,
    pub renamed_file: bool,
    pub deleted_file: bool,
    pub diff: String,
}

impl MrChange {
    #[allow(dead_code)]
    pub fn status(&self) -> &'static str {
        if self.new_file {
            "added"
        } else if self.deleted_file {
            "deleted"
        } else if self.renamed_file {
            "renamed"
        } else {
            "modified"
        }
    }

    pub fn display_path(&self) -> &str {
        if !self.new_path.is_empty() {
            &self.new_path
        } else {
            &self.old_path
        }
    }

    /// Counts `(added, removed)` lines in the unified diff hunk body.
    #[allow(dead_code)]
    pub fn line_stats(&self) -> (usize, usize) {
        let mut added = 0usize;
        let mut removed = 0usize;
        for line in self.diff.lines() {
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
                continue;
            }
            if line.starts_with('+') {
                added += 1;
            } else if line.starts_with('-') {
                removed += 1;
            }
        }
        (added, removed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftNote {
    pub id: u64,
    pub note: String,
    pub position: Option<NotePosition>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MrCommit {
    pub id: String,
    pub short_id: String,
    pub title: String,
    pub author_name: String,
    pub created_at: String,
    pub web_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwardEmoji {
    pub id: u64,
    pub name: String,
    pub user: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MrApprovals {
    pub approved: bool,
    pub approvals_required: u32,
    pub approvals_left: u32,
    pub approved_by: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineSchedule {
    pub id: u64,
    pub description: String,
    pub git_ref: String,
    pub cron: String,
    pub active: bool,
    pub next_run_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageInfo {
    pub id: u64,
    pub name: String,
    pub version: String,
    pub package_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryRepo {
    pub id: u64,
    pub path: String,
    pub location: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePosition {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub base_sha: Option<String>,
    pub head_sha: Option<String>,
    pub start_sha: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub system: bool,
    pub resolvable: bool,
    pub resolved: bool,
    pub position: Option<NotePosition>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discussion {
    pub id: String,
    pub individual_note: bool,
    pub notes: Vec<Note>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub author: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub web_url: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pipeline {
    pub id: u64,
    pub status: String,
    pub git_ref: String,
    pub sha: String,
    pub web_url: String,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub stage: String,
    pub status: String,
    pub web_url: String,
    pub duration: Option<u64>,
    pub allow_failure: bool,
    pub has_artifacts: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiLintResult {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub merged_yaml: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: u64,
    pub action_name: String,
    pub target_type: String,
    pub target_iid: Option<u64>,
    pub title: String,
    pub project_path: String,
    pub author: String,
    pub target_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetSummary {
    pub id: u64,
    pub title: String,
    pub file_name: String,
    pub visibility: String,
    pub web_url: String,
    pub raw_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub name: String,
    pub description: String,
    pub released_at: String,
    pub web_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    pub id: u64,
    pub name: String,
    pub state: String,
    pub external_url: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CreateMrOptions<'a> {
    pub source: &'a str,
    pub target: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub draft: bool,
    pub remove_source_branch: bool,
    pub squash: bool,
    pub assignee_ids: Vec<u64>,
    pub reviewer_ids: Vec<u64>,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct MergeMrOptions {
    pub squash: bool,
    pub remove_source_branch: bool,
    pub merge_when_pipeline_succeeds: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CreateIssueOptions<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub labels: Vec<String>,
    pub assignee_ids: Vec<u64>,
    pub milestone_id: Option<u64>,
}

pub fn list_projects(server: &ResolvedServer) -> Result<(Vec<Repo>, bool), String> {
    let mut all = Vec::new();
    let mut truncated = false;
    for page in 1..=PAGES {
        let path = format!(
            "/projects?membership=true&order_by=last_activity_at&sort=desc&per_page={PER_PAGE}&page={page}"
        );
        let (body, _) = get_with_headers(server, &path)?;
        let batch = parse_projects(&body)?;
        let full = batch.len() as u32 == PER_PAGE;
        all.extend(batch);
        if !full {
            break;
        }
        if page == PAGES {
            truncated = true;
        }
    }
    Ok((all, truncated))
}

pub fn project(server: &ResolvedServer, path: &str) -> Result<ProjectMeta, String> {
    let body = get(server, &format!("/projects/{}", git::encode_project(path)))?;
    parse_project(&body)
}

pub fn merge_requests(
    server: &ResolvedServer,
    id: u64,
    state: &str,
    scope: Option<&str>,
    source_branch: Option<&str>,
) -> Result<Vec<MergeRequest>, String> {
    merge_requests_since(server, id, state, scope, source_branch, None)
}

pub fn merge_requests_since(
    server: &ResolvedServer,
    id: u64,
    state: &str,
    scope: Option<&str>,
    source_branch: Option<&str>,
    updated_after: Option<&str>,
) -> Result<Vec<MergeRequest>, String> {
    let mut path = format!(
        "/projects/{id}/merge_requests?state={}&order_by=updated_at&sort=desc&per_page=50",
        git::encode_component(state)
    );
    if let Some(scope) = scope.filter(|s| !s.is_empty() && *s != "all") {
        path.push_str("&scope=");
        path.push_str(&git::encode_component(scope));
    }
    if let Some(branch) = source_branch {
        path.push_str("&source_branch=");
        path.push_str(&git::encode_component(branch));
    }
    if let Some(since) = updated_after.filter(|s| !s.is_empty()) {
        path.push_str("&updated_after=");
        path.push_str(&git::encode_component(since));
    }
    parse_merge_requests(&get(server, &path)?)
}

pub fn list_draft_notes(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
) -> Result<Vec<DraftNote>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/merge_requests/{iid}/draft_notes?per_page=100"),
    )?;
    parse_draft_notes(&body)
}

#[allow(clippy::too_many_arguments)]
pub fn create_draft_note(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    note_body: &str,
    refs: Option<&DiffRefs>,
    old_path: Option<&str>,
    new_path: Option<&str>,
    old_line: Option<u32>,
    new_line: Option<u32>,
) -> Result<DraftNote, String> {
    let mut payload = serde_json::Map::new();
    payload.insert("note".into(), json!(note_body));
    if let (Some(refs), Some(op), Some(np)) = (refs, old_path, new_path) {
        let mut pos = serde_json::Map::new();
        pos.insert("position_type".into(), json!("text"));
        pos.insert("base_sha".into(), json!(refs.base_sha));
        pos.insert("start_sha".into(), json!(refs.start_sha));
        pos.insert("head_sha".into(), json!(refs.head_sha));
        pos.insert("old_path".into(), json!(op));
        pos.insert("new_path".into(), json!(np));
        if let Some(l) = old_line {
            pos.insert("old_line".into(), json!(l));
        }
        if let Some(l) = new_line {
            pos.insert("new_line".into(), json!(l));
        }
        payload.insert("position".into(), Value::Object(pos));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/draft_notes"),
        Some(body.into_bytes()),
    )?;
    parse_one_draft_note(&value).ok_or_else(|| "GitLab did not return the draft note".to_owned())
}

pub fn publish_draft_notes(server: &ResolvedServer, id: u64, iid: u64) -> Result<(), String> {
    let _ = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/draft_notes/bulk_publish"),
        None,
    )?;
    Ok(())
}

pub fn delete_draft_note(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    draft_id: u64,
) -> Result<(), String> {
    let _ = send(
        server,
        "DELETE",
        &format!("/projects/{id}/merge_requests/{iid}/draft_notes/{draft_id}"),
        None,
    )?;
    Ok(())
}

pub fn update_mr_note(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    note_id: u64,
    body_text: &str,
) -> Result<(), String> {
    let body = json!({ "body": body_text }).to_string();
    let _ = send(
        server,
        "PUT",
        &format!("/projects/{id}/merge_requests/{iid}/notes/{note_id}"),
        Some(body.into_bytes()),
    )?;
    Ok(())
}

pub fn delete_mr_note(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    note_id: u64,
) -> Result<(), String> {
    let _ = send(
        server,
        "DELETE",
        &format!("/projects/{id}/merge_requests/{iid}/notes/{note_id}"),
        None,
    )?;
    Ok(())
}

pub fn add_mr_note_emoji(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    note_id: u64,
    emoji_name: &str,
) -> Result<AwardEmoji, String> {
    let body = json!({ "name": emoji_name }).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/notes/{note_id}/award_emoji"),
        Some(body.into_bytes()),
    )?;
    Ok(AwardEmoji {
        id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
        name: value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(emoji_name)
            .to_owned(),
        user: value
            .get("user")
            .and_then(|u| u.get("username"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

pub fn mr_commits(server: &ResolvedServer, id: u64, iid: u64) -> Result<Vec<MrCommit>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/merge_requests/{iid}/commits?per_page=100"),
    )?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned MR commits that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned MR commits that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(MrCommit {
                id: v.get("id")?.as_str()?.to_owned(),
                short_id: v
                    .get("short_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                title: v
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                author_name: v
                    .get("author_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                created_at: v
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                web_url: v
                    .get("web_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

pub fn parse_draft_notes(body: &str) -> Result<Vec<DraftNote>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| "GitLab returned draft notes that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned draft notes that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_draft_note).collect())
}

fn parse_one_draft_note(v: &Value) -> Option<DraftNote> {
    let id = v.get("id")?.as_u64()?;
    let note = v.get("note").and_then(Value::as_str).unwrap_or("").to_owned();
    let position = v.get("position").and_then(|p| {
        if !p.is_object() {
            return None;
        }
        Some(NotePosition {
            old_path: p.get("old_path").and_then(Value::as_str).map(str::to_owned),
            new_path: p.get("new_path").and_then(Value::as_str).map(str::to_owned),
            old_line: p.get("old_line").and_then(Value::as_u64).map(|n| n as u32),
            new_line: p.get("new_line").and_then(Value::as_u64).map(|n| n as u32),
            base_sha: p.get("base_sha").and_then(Value::as_str).map(str::to_owned),
            head_sha: p.get("head_sha").and_then(Value::as_str).map(str::to_owned),
            start_sha: p.get("start_sha").and_then(Value::as_str).map(str::to_owned),
        })
    });
    Some(DraftNote { id, note, position })
}

/// Parses a GitLab suggestion block ```` ```suggestion:-a+b\n...\n``` ```` from a note body.
/// Returns `(lines_above, lines_below, replacement_text)`.
pub fn extract_suggestion(body: &str) -> Option<(u32, u32, String)> {
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("```suggestion") {
            let (above, below) = parse_suggestion_offsets(rest);
            let mut replacement = Vec::new();
            for inner in lines.by_ref() {
                if inner.trim() == "```" {
                    return Some((above, below, replacement.join("\n")));
                }
                replacement.push(inner);
            }
        }
    }
    None
}

fn parse_suggestion_offsets(spec: &str) -> (u32, u32) {
    let Some(spec) = spec.strip_prefix(':') else {
        return (0, 0);
    };
    let mut above = 0u32;
    let mut below = 0u32;
    if let Some(rest) = spec.strip_prefix('-') {
        let (a, b) = rest.split_once('+').unwrap_or((rest, "0"));
        above = a.parse().unwrap_or(0);
        below = b.parse().unwrap_or(0);
    }
    (above, below)
}

pub fn merge_request(server: &ResolvedServer, id: u64, iid: u64) -> Result<MergeRequest, String> {
    let body = get(server, &format!("/projects/{id}/merge_requests/{iid}"))?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned a merge request that is not JSON".to_owned())?;
    parse_one_merge_request(&value)
        .ok_or_else(|| gitlab_message(&value).unwrap_or_else(|| "GitLab returned no merge request".into()))
}

pub fn commit_merge_requests(
    server: &ResolvedServer,
    id: u64,
    sha: &str,
) -> Result<Vec<MergeRequest>, String> {
    let body = get(
        server,
        &format!(
            "/projects/{id}/repository/commits/{}/merge_requests",
            git::encode_component(sha)
        ),
    )?;
    parse_merge_requests(&body)
}

pub fn mr_changes(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
) -> Result<(Option<DiffRefs>, Vec<MrChange>), String> {
    let body = get(
        server,
        &format!("/projects/{id}/merge_requests/{iid}/changes"),
    )?;
    parse_mr_changes(&body)
}

pub fn mr_discussions(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
) -> Result<Vec<Discussion>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/merge_requests/{iid}/discussions?per_page=100"),
    )?;
    parse_discussions(&body)
}

pub fn create_mr_note(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    body_text: &str,
) -> Result<Note, String> {
    let body = json!({ "body": body_text }).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/notes"),
        Some(body.into_bytes()),
    )?;
    parse_note(&value).ok_or_else(|| "GitLab did not return the note".to_owned())
}

#[allow(clippy::too_many_arguments)]
pub fn create_mr_diff_discussion(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    refs: &DiffRefs,
    old_path: &str,
    new_path: &str,
    old_line: Option<u32>,
    new_line: Option<u32>,
    body_text: &str,
) -> Result<Discussion, String> {
    let mut pos = serde_json::Map::new();
    pos.insert("position_type".into(), json!("text"));
    pos.insert("base_sha".into(), json!(refs.base_sha));
    pos.insert("start_sha".into(), json!(refs.start_sha));
    pos.insert("head_sha".into(), json!(refs.head_sha));
    pos.insert("old_path".into(), json!(old_path));
    pos.insert("new_path".into(), json!(new_path));
    if let Some(line) = old_line {
        pos.insert("old_line".into(), json!(line));
    }
    if let Some(line) = new_line {
        pos.insert("new_line".into(), json!(line));
    }
    let body = json!({
        "body": body_text,
        "position": Value::Object(pos),
    })
    .to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/discussions"),
        Some(body.into_bytes()),
    )?;
    parse_one_discussion(&value).ok_or_else(|| "GitLab did not return the discussion".to_owned())
}

pub fn reply_mr_discussion(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    discussion_id: &str,
    body_text: &str,
) -> Result<Note, String> {
    let body = json!({ "body": body_text }).to_string();
    let value = send(
        server,
        "POST",
        &format!(
            "/projects/{id}/merge_requests/{iid}/discussions/{}/notes",
            git::encode_component(discussion_id)
        ),
        Some(body.into_bytes()),
    )?;
    parse_note(&value).ok_or_else(|| "GitLab did not return the reply".to_owned())
}

pub fn resolve_mr_discussion(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    discussion_id: &str,
    resolved: bool,
) -> Result<(), String> {
    let body = json!({ "resolved": resolved }).to_string();
    let _ = send(
        server,
        "PUT",
        &format!(
            "/projects/{id}/merge_requests/{iid}/discussions/{}",
            git::encode_component(discussion_id)
        ),
        Some(body.into_bytes()),
    )?;
    Ok(())
}

pub fn file_raw(
    server: &ResolvedServer,
    id: u64,
    file_path: &str,
    git_ref: &str,
) -> Result<Option<String>, String> {
    let path = format!(
        "/projects/{id}/repository/files/{}/raw?ref={}",
        git::encode_project(file_path),
        git::encode_component(git_ref)
    );
    let (status, body, _) = call(server, "GET", &path, None)?;
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(http_error(status, &body));
    }
    Ok(Some(body))
}

pub fn branches(server: &ResolvedServer, id: u64) -> Result<Vec<String>, String> {
    let (items, _) = search_branches(server, id, "", 1)?;
    Ok(items)
}

pub fn search_branches(
    server: &ResolvedServer,
    id: u64,
    query: &str,
    page: u32,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut path = format!("/projects/{id}/repository/branches?per_page=30&page={page}");
    if !query.trim().is_empty() {
        path.push_str("&search=");
        path.push_str(&git::encode_component(query.trim()));
    }
    let (body, headers) = get_with_headers(server, &path)?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|_| "GitLab returned branches that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned branches that are not a list".into()));
    };
    let names = items
        .iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect();
    Ok((names, next_page(&headers)))
}

pub fn search_members(
    server: &ResolvedServer,
    id: u64,
    query: &str,
    page: u32,
) -> Result<(Vec<UserSummary>, Option<String>), String> {
    let mut path = format!("/projects/{id}/members/all?per_page=30&page={page}");
    if !query.trim().is_empty() {
        path.push_str("&query=");
        path.push_str(&git::encode_component(query.trim()));
    }
    let (body, headers) = get_with_headers(server, &path)?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|_| "GitLab returned members that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned members that are not a list".into()));
    };
    let users = items
        .iter()
        .filter_map(|u| {
            Some(UserSummary {
                id: u.get("id")?.as_u64()?,
                username: u.get("username")?.as_str()?.to_owned(),
                name: u
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect();
    Ok((users, next_page(&headers)))
}

pub fn search_labels(
    server: &ResolvedServer,
    id: u64,
    query: &str,
    page: u32,
) -> Result<(Vec<LabelInfo>, Option<String>), String> {
    let mut path = format!("/projects/{id}/labels?per_page=30&page={page}");
    if !query.trim().is_empty() {
        path.push_str("&search=");
        path.push_str(&git::encode_component(query.trim()));
    }
    let (body, headers) = get_with_headers(server, &path)?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|_| "GitLab returned labels that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned labels that are not a list".into()));
    };
    let labels = items
        .iter()
        .filter_map(|l| {
            Some(LabelInfo {
                name: l.get("name")?.as_str()?.to_owned(),
                color: l
                    .get("color")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                description: l
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect();
    Ok((labels, next_page(&headers)))
}

pub fn milestones(server: &ResolvedServer, id: u64) -> Result<Vec<MilestoneInfo>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/milestones?state=active&per_page=50"),
    )?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|_| "GitLab returned milestones that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned milestones that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|m| {
            Some(MilestoneInfo {
                id: m.get("id")?.as_u64()?,
                iid: m.get("iid").and_then(Value::as_u64).unwrap_or(0),
                title: m.get("title")?.as_str()?.to_owned(),
            })
        })
        .collect())
}

pub fn create_merge_request(
    server: &ResolvedServer,
    id: u64,
    opts: &CreateMrOptions<'_>,
) -> Result<MergeRequest, String> {
    let mut payload = serde_json::Map::new();
    payload.insert("source_branch".into(), json!(opts.source));
    payload.insert("target_branch".into(), json!(opts.target));
    payload.insert("title".into(), json!(opts.title));
    payload.insert("description".into(), json!(opts.description));
    payload.insert("draft".into(), json!(opts.draft));
    if opts.remove_source_branch {
        payload.insert("remove_source_branch".into(), json!(true));
    }
    if opts.squash {
        payload.insert("squash".into(), json!(true));
    }
    if !opts.assignee_ids.is_empty() {
        payload.insert("assignee_ids".into(), json!(opts.assignee_ids));
    }
    if !opts.reviewer_ids.is_empty() {
        payload.insert("reviewer_ids".into(), json!(opts.reviewer_ids));
    }
    if !opts.labels.is_empty() {
        payload.insert("labels".into(), json!(opts.labels.join(",")));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests"),
        Some(body.into_bytes()),
    )?;
    parse_one_merge_request(&value)
        .ok_or_else(|| "GitLab did not return the merge request".to_owned())
}

pub fn update_merge_request(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    title: Option<&str>,
    state_event: Option<&str>,
) -> Result<MergeRequest, String> {
    let mut payload = serde_json::Map::new();
    if let Some(title) = title {
        payload.insert("title".into(), json!(title));
    }
    if let Some(state_event) = state_event {
        payload.insert("state_event".into(), json!(state_event));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "PUT",
        &format!("/projects/{id}/merge_requests/{iid}"),
        Some(body.into_bytes()),
    )?;
    parse_one_merge_request(&value)
        .ok_or_else(|| "GitLab did not return the updated merge request".to_owned())
}

pub fn approve(server: &ResolvedServer, id: u64, iid: u64) -> Result<(), String> {
    let _ = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/approve"),
        None,
    )?;
    Ok(())
}

pub fn unapprove(server: &ResolvedServer, id: u64, iid: u64) -> Result<(), String> {
    let _ = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/unapprove"),
        None,
    )?;
    Ok(())
}

pub fn merge(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    opts: &MergeMrOptions,
) -> Result<(), String> {
    let mut payload = serde_json::Map::new();
    if opts.squash {
        payload.insert("squash".into(), json!(true));
    }
    if opts.remove_source_branch {
        payload.insert("should_remove_source_branch".into(), json!(true));
    }
    if opts.merge_when_pipeline_succeeds {
        payload.insert("merge_when_pipeline_succeeds".into(), json!(true));
    }
    let body = if payload.is_empty() {
        None
    } else {
        Some(Value::Object(payload).to_string().into_bytes())
    };
    let _ = send(
        server,
        "PUT",
        &format!("/projects/{id}/merge_requests/{iid}/merge"),
        body,
    )?;
    Ok(())
}

pub fn issues(
    server: &ResolvedServer,
    id: u64,
    state: &str,
    scope: Option<&str>,
) -> Result<Vec<Issue>, String> {
    let mut path = format!(
        "/projects/{id}/issues?state={}&order_by=updated_at&sort=desc&per_page=50",
        git::encode_component(state)
    );
    if let Some(scope) = scope.filter(|s| !s.is_empty() && *s != "all") {
        path.push_str("&scope=");
        path.push_str(&git::encode_component(scope));
    }
    parse_issues(&get(server, &path)?)
}

pub fn issue(server: &ResolvedServer, id: u64, iid: u64) -> Result<Issue, String> {
    let body = get(server, &format!("/projects/{id}/issues/{iid}"))?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned an issue that is not JSON".to_owned())?;
    parse_one_issue(&value)
        .ok_or_else(|| gitlab_message(&value).unwrap_or_else(|| "GitLab returned no issue".into()))
}

pub fn issue_notes(server: &ResolvedServer, id: u64, iid: u64) -> Result<Vec<Note>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/issues/{iid}/notes?sort=asc&per_page=100"),
    )?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned issue notes that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned issue notes that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_note).collect())
}

pub fn create_issue(
    server: &ResolvedServer,
    id: u64,
    opts: &CreateIssueOptions<'_>,
) -> Result<Issue, String> {
    let mut payload = serde_json::Map::new();
    payload.insert("title".into(), json!(opts.title));
    if !opts.description.trim().is_empty() {
        payload.insert("description".into(), json!(opts.description));
    }
    if !opts.labels.is_empty() {
        payload.insert("labels".into(), json!(opts.labels.join(",")));
    }
    if !opts.assignee_ids.is_empty() {
        payload.insert("assignee_ids".into(), json!(opts.assignee_ids));
    }
    if let Some(milestone_id) = opts.milestone_id {
        payload.insert("milestone_id".into(), json!(milestone_id));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/issues"),
        Some(body.into_bytes()),
    )?;
    parse_one_issue(&value).ok_or_else(|| "GitLab did not return the issue".to_owned())
}

pub fn update_issue(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    state_event: &str,
) -> Result<Issue, String> {
    let body = json!({ "state_event": state_event }).to_string();
    let value = send(
        server,
        "PUT",
        &format!("/projects/{id}/issues/{iid}"),
        Some(body.into_bytes()),
    )?;
    parse_one_issue(&value).ok_or_else(|| "GitLab did not return the updated issue".to_owned())
}

pub fn create_issue_note(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    body_text: &str,
) -> Result<Note, String> {
    let body = json!({ "body": body_text }).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/issues/{iid}/notes"),
        Some(body.into_bytes()),
    )?;
    parse_note(&value).ok_or_else(|| "GitLab did not return the comment".to_owned())
}

pub fn pipelines(
    server: &ResolvedServer,
    id: u64,
    git_ref: Option<&str>,
) -> Result<Vec<Pipeline>, String> {
    let mut path = format!("/projects/{id}/pipelines?per_page=25");
    if let Some(r) = git_ref.filter(|r| !r.is_empty()) {
        path.push_str("&ref=");
        path.push_str(&git::encode_component(r));
    }
    parse_pipelines(&get(server, &path)?)
}

pub fn pipeline_jobs(
    server: &ResolvedServer,
    id: u64,
    pipeline_id: u64,
) -> Result<Vec<Job>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/pipelines/{pipeline_id}/jobs?per_page=100"),
    )?;
    parse_jobs(&body)
}

pub fn job_trace(server: &ResolvedServer, id: u64, job_id: u64) -> Result<String, String> {
    get(server, &format!("/projects/{id}/jobs/{job_id}/trace"))
}

pub fn retry_job(server: &ResolvedServer, id: u64, job_id: u64) -> Result<Job, String> {
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/jobs/{job_id}/retry"),
        None,
    )?;
    parse_one_job(&value).ok_or_else(|| "GitLab did not return the retried job".to_owned())
}

pub fn cancel_job(server: &ResolvedServer, id: u64, job_id: u64) -> Result<Job, String> {
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/jobs/{job_id}/cancel"),
        None,
    )?;
    parse_one_job(&value).ok_or_else(|| "GitLab did not return the cancelled job".to_owned())
}

pub fn play_job(server: &ResolvedServer, id: u64, job_id: u64) -> Result<Job, String> {
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/jobs/{job_id}/play"),
        None,
    )?;
    parse_one_job(&value).ok_or_else(|| "GitLab did not return the triggered job".to_owned())
}

pub fn retry_pipeline(server: &ResolvedServer, id: u64, pipeline_id: u64) -> Result<Pipeline, String> {
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/pipelines/{pipeline_id}/retry"),
        None,
    )?;
    parse_one_pipeline(&value).ok_or_else(|| "GitLab did not return the pipeline".to_owned())
}

pub fn cancel_pipeline(server: &ResolvedServer, id: u64, pipeline_id: u64) -> Result<Pipeline, String> {
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/pipelines/{pipeline_id}/cancel"),
        None,
    )?;
    parse_one_pipeline(&value).ok_or_else(|| "GitLab did not return the pipeline".to_owned())
}

pub fn create_pipeline_with_vars(
    server: &ResolvedServer,
    id: u64,
    git_ref: &str,
    vars: &[(String, String)],
) -> Result<Pipeline, String> {
    let mut payload = serde_json::Map::new();
    payload.insert("ref".into(), json!(git_ref));
    if !vars.is_empty() {
        let items: Vec<Value> = vars
            .iter()
            .map(|(k, v)| json!({ "key": k, "value": v }))
            .collect();
        payload.insert("variables".into(), Value::Array(items));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/pipeline"),
        Some(body.into_bytes()),
    )?;
    parse_one_pipeline(&value).ok_or_else(|| "GitLab did not return the pipeline".to_owned())
}

pub fn pipeline_schedules(
    server: &ResolvedServer,
    id: u64,
) -> Result<Vec<PipelineSchedule>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/pipeline_schedules?per_page=50"),
    )?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned pipeline schedules that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned pipeline schedules that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(PipelineSchedule {
                id: v.get("id")?.as_u64()?,
                description: v
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                git_ref: v
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                cron: v
                    .get("cron")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                active: v.get("active").and_then(Value::as_bool).unwrap_or(false),
                next_run_at: v
                    .get("next_run_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

pub fn play_pipeline_schedule(
    server: &ResolvedServer,
    id: u64,
    schedule_id: u64,
) -> Result<(), String> {
    let _ = send(
        server,
        "POST",
        &format!("/projects/{id}/pipeline_schedules/{schedule_id}/play"),
        None,
    )?;
    Ok(())
}

pub fn mr_approvals(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
) -> Result<MrApprovals, String> {
    let body = get(
        server,
        &format!("/projects/{id}/merge_requests/{iid}/approvals"),
    )?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned approvals that are not JSON".to_owned())?;
    let approved_by = value
        .get("approved_by")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| {
                    let user = entry.get("user").unwrap_or(entry);
                    user.get("name")
                        .or_else(|| user.get("username"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(MrApprovals {
        approved: value
            .get("approved")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        approvals_required: value
            .get("approvals_required")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
        approvals_left: value
            .get("approvals_left")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
        approved_by,
    })
}

pub fn update_mr_metadata(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    assignee_ids: Option<&[u64]>,
    reviewer_ids: Option<&[u64]>,
    labels: Option<&[String]>,
    milestone_id: Option<u64>,
) -> Result<MergeRequest, String> {
    let mut payload = serde_json::Map::new();
    if let Some(a) = assignee_ids {
        payload.insert("assignee_ids".into(), json!(a));
    }
    if let Some(r) = reviewer_ids {
        payload.insert("reviewer_ids".into(), json!(r));
    }
    if let Some(l) = labels {
        payload.insert("labels".into(), json!(l.join(",")));
    }
    if let Some(m) = milestone_id {
        payload.insert("milestone_id".into(), json!(m));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "PUT",
        &format!("/projects/{id}/merge_requests/{iid}"),
        Some(body.into_bytes()),
    )?;
    parse_one_merge_request(&value)
        .ok_or_else(|| "GitLab did not return the updated merge request".to_owned())
}

pub fn update_issue_metadata(
    server: &ResolvedServer,
    id: u64,
    iid: u64,
    assignee_ids: Option<&[u64]>,
    labels: Option<&[String]>,
    milestone_id: Option<u64>,
) -> Result<Issue, String> {
    let mut payload = serde_json::Map::new();
    if let Some(a) = assignee_ids {
        payload.insert("assignee_ids".into(), json!(a));
    }
    if let Some(l) = labels {
        payload.insert("labels".into(), json!(l.join(",")));
    }
    if let Some(m) = milestone_id {
        payload.insert("milestone_id".into(), json!(m));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "PUT",
        &format!("/projects/{id}/issues/{iid}"),
        Some(body.into_bytes()),
    )?;
    parse_one_issue(&value).ok_or_else(|| "GitLab did not return the updated issue".to_owned())
}

pub fn packages(server: &ResolvedServer, id: u64) -> Result<Vec<PackageInfo>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/packages?order_by=created_at&sort=desc&per_page=30"),
    )?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned packages that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned packages that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(PackageInfo {
                id: v.get("id")?.as_u64()?,
                name: v.get("name")?.as_str()?.to_owned(),
                version: v
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                package_type: v
                    .get("package_type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

pub fn registry_repositories(
    server: &ResolvedServer,
    id: u64,
) -> Result<Vec<RegistryRepo>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/registry/repositories?per_page=30"),
    )?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|_| "GitLab returned container repositories that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value).unwrap_or_else(|| {
            "GitLab returned container repositories that are not a list".into()
        }));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(RegistryRepo {
                id: v.get("id")?.as_u64()?,
                path: v.get("path")?.as_str()?.to_owned(),
                location: v
                    .get("location")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

/// Strips ANSI CSI/OSC escape sequences and GitLab CI section markers from job logs.
pub fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i < bytes.len() && bytes[i] == b'[' {
                i += 1;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else if i < bytes.len() && bytes[i] == b']' {
                i += 1;
                while i < bytes.len() && bytes[i] != 0x07 {
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == 0x07 {
                    i += 1;
                }
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        if ch != '\r' {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

/// Parses multiline `KEY=VALUE` lines for pipeline variables.
pub fn parse_pipeline_vars(raw: &str) -> Vec<(String, String)> {
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            let k = k.trim();
            if k.is_empty() {
                return None;
            }
            Some((k.to_owned(), v.trim().to_owned()))
        })
        .collect()
}

pub fn create_snippet(
    server: &ResolvedServer,
    project_id: Option<u64>,
    title: &str,
    visibility: &str,
    file_name: &str,
    content: &str,
) -> Result<String, String> {
    let body = json!({
        "title": title,
        "visibility": visibility,
        "files": [{ "file_path": file_name, "content": content }]
    })
    .to_string();
    let path = match project_id {
        Some(id) => format!("/projects/{id}/snippets"),
        None => "/snippets".into(),
    };
    let value = send(server, "POST", &path, Some(body.into_bytes()))?;
    value
        .get("web_url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "GitLab did not return the snippet URL".to_owned())
}

pub fn create_project(
    server: &ResolvedServer,
    name: &str,
    visibility: &str,
) -> Result<String, String> {
    let body = json!({ "name": name, "visibility": visibility }).to_string();
    let value = send(server, "POST", "/projects", Some(body.into_bytes()))?;
    value
        .get("http_url_to_repo")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "GitLab did not return the new project's URL".to_owned())
}

pub fn ci_lint(
    server: &ResolvedServer,
    project_id: u64,
    content: &str,
) -> Result<CiLintResult, String> {
    let body = json!({
        "content": content,
        "include_merged_yaml": true,
    })
    .to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{project_id}/ci/lint"),
        Some(body.into_bytes()),
    )?;
    parse_ci_lint(&value)
}

pub fn rebase_merge_request(
    server: &ResolvedServer,
    project_id: u64,
    iid: u64,
) -> Result<(), String> {
    let _ = send(
        server,
        "PUT",
        &format!("/projects/{project_id}/merge_requests/{iid}/rebase"),
        None,
    )?;
    Ok(())
}

pub fn search_issues(
    server: &ResolvedServer,
    project_id: u64,
    query: &str,
    page: u32,
) -> Result<(Vec<Issue>, Option<String>), String> {
    let mut path = format!(
        "/projects/{project_id}/issues?state=opened&order_by=updated_at&sort=desc&per_page=30&page={page}"
    );
    if !query.trim().is_empty() {
        path.push_str("&search=");
        path.push_str(&git::encode_component(query.trim()));
    }
    let (body, headers) = get_with_headers(server, &path)?;
    Ok((parse_issues(&body)?, next_page(&headers)))
}

pub fn search_merge_requests(
    server: &ResolvedServer,
    project_id: u64,
    query: &str,
    limit: u32,
) -> Result<Vec<MergeRequest>, String> {
    let per_page = limit.clamp(1, 50);
    let mut path = format!(
        "/projects/{project_id}/merge_requests?state=all&order_by=updated_at&sort=desc&per_page={per_page}"
    );
    if !query.trim().is_empty() {
        path.push_str("&search=");
        path.push_str(&git::encode_component(query.trim()));
    }
    parse_merge_requests(&get(server, &path)?)
}

pub fn todos(server: &ResolvedServer) -> Result<Vec<TodoItem>, String> {
    let body = get(server, "/todos?state=pending&per_page=50")?;
    parse_todos(&body)
}

pub fn mark_todo_done(server: &ResolvedServer, id: u64) -> Result<(), String> {
    let _ = send(server, "POST", &format!("/todos/{id}/mark_as_done"), None)?;
    Ok(())
}

pub fn mark_all_todos_done(server: &ResolvedServer) -> Result<(), String> {
    let _ = send(server, "POST", "/todos/mark_as_done", None)?;
    Ok(())
}

pub fn list_snippets(
    server: &ResolvedServer,
    project_id: Option<u64>,
) -> Result<Vec<SnippetSummary>, String> {
    let path = match project_id {
        Some(id) => format!("/projects/{id}/snippets?per_page=50"),
        None => "/snippets?per_page=50".into(),
    };
    parse_snippets(&get(server, &path)?)
}

pub fn snippet_raw(
    server: &ResolvedServer,
    project_id: Option<u64>,
    snippet_id: u64,
) -> Result<String, String> {
    let path = match project_id {
        Some(id) => format!("/projects/{id}/snippets/{snippet_id}/raw"),
        None => format!("/snippets/{snippet_id}/raw"),
    };
    get(server, &path)
}

pub fn releases(server: &ResolvedServer, project_id: u64) -> Result<Vec<ReleaseInfo>, String> {
    let body = get(server, &format!("/projects/{project_id}/releases?per_page=30"))?;
    parse_releases(&body)
}

pub fn create_release(
    server: &ResolvedServer,
    project_id: u64,
    tag_name: &str,
    name: &str,
    description: &str,
    git_ref: Option<&str>,
) -> Result<ReleaseInfo, String> {
    let mut payload = serde_json::Map::new();
    payload.insert("tag_name".into(), json!(tag_name));
    payload.insert("name".into(), json!(name));
    if !description.trim().is_empty() {
        payload.insert("description".into(), json!(description));
    }
    if let Some(r) = git_ref.filter(|r| !r.trim().is_empty()) {
        payload.insert("ref".into(), json!(r.trim()));
    }
    let body = Value::Object(payload).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{project_id}/releases"),
        Some(body.into_bytes()),
    )?;
    parse_one_release(&value).ok_or_else(|| "GitLab did not return the release".to_owned())
}

pub fn environments(
    server: &ResolvedServer,
    project_id: u64,
) -> Result<Vec<EnvironmentInfo>, String> {
    let body = get(
        server,
        &format!("/projects/{project_id}/environments?states=available&per_page=50"),
    )?;
    parse_environments(&body)
}

pub fn exchange_oauth_code(
    server_web: &str,
    client_id: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<String, String> {
    if !git::is_https_origin(server_web) {
        return Err(format!(
            "Refused to exchange OAuth credentials over plain HTTP ({server_web}). Use {} instead.",
            git::suggest_https_origin(server_web)
        ));
    }
    let body = json!({
        "client_id": client_id,
        "code": code,
        "grant_type": "authorization_code",
        "redirect_uri": redirect_uri,
        "code_verifier": code_verifier,
    })
    .to_string();
    let request = HttpRequest {
        method: "POST".into(),
        url: format!("{server_web}/oauth/token"),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: Some(body.into_bytes()),
        timeout_ms: Some(20_000),
    };
    let response = host::fetch(&request).map_err(|e| e.to_string())?;
    let text = response.text();
    if !(200..300).contains(&response.status) {
        return Err(http_error(response.status, &text));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| "GitLab OAuth token response was not JSON".to_owned())?;
    value
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "GitLab OAuth response did not include access_token".to_owned())
}

pub fn parse_ci_lint(value: &Value) -> Result<CiLintResult, String> {
    let valid = value.get("valid").and_then(Value::as_bool).unwrap_or(false);
    let errors = string_list(value, "errors");
    let warnings = string_list(value, "warnings");
    let merged_yaml = value
        .get("merged_yaml")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(CiLintResult {
        valid,
        errors,
        warnings,
        merged_yaml,
    })
}

pub fn parse_todos(body: &str) -> Result<Vec<TodoItem>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| "GitLab returned to-dos that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned to-dos that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            let target = v.get("target");
            Some(TodoItem {
                id: v.get("id")?.as_u64()?,
                action_name: v
                    .get("action_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                target_type: v
                    .get("target_type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                target_iid: target.and_then(|t| t.get("iid")).and_then(Value::as_u64),
                title: target
                    .and_then(|t| t.get("title"))
                    .and_then(Value::as_str)
                    .or_else(|| v.get("body").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_owned(),
                project_path: v
                    .get("project")
                    .and_then(|p| p.get("path_with_namespace"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                author: v
                    .get("author")
                    .and_then(|a| a.get("name").or_else(|| a.get("username")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                target_url: v
                    .get("target_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

pub fn parse_snippets(body: &str) -> Result<Vec<SnippetSummary>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| "GitLab returned snippets that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned snippets that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(SnippetSummary {
                id: v.get("id")?.as_u64()?,
                title: v
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                file_name: v
                    .get("file_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                visibility: v
                    .get("visibility")
                    .and_then(Value::as_str)
                    .unwrap_or("private")
                    .to_owned(),
                web_url: v
                    .get("web_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                raw_url: v
                    .get("raw_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

pub fn parse_releases(body: &str) -> Result<Vec<ReleaseInfo>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| "GitLab returned releases that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned releases that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_release).collect())
}

fn parse_one_release(v: &Value) -> Option<ReleaseInfo> {
    Some(ReleaseInfo {
        tag_name: v.get("tag_name")?.as_str()?.to_owned(),
        name: v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        released_at: v
            .get("released_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        web_url: v
            .get("_links")
            .and_then(|l| l.get("self"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

pub fn parse_environments(body: &str) -> Result<Vec<EnvironmentInfo>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| "GitLab returned environments that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned environments that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(EnvironmentInfo {
                id: v.get("id")?.as_u64()?,
                name: v.get("name")?.as_str()?.to_owned(),
                state: v
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("available")
                    .to_owned(),
                external_url: v
                    .get("external_url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect())
}

pub fn parse_projects(body: &str) -> Result<Vec<Repo>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned a project list that is not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned a project list that is not a list".into()));
    };
    Ok(items.iter().filter_map(parse_repo).collect())
}

fn parse_repo(value: &Value) -> Option<Repo> {
    let name = value.get("path_with_namespace")?.as_str()?.to_owned();
    let https = value.get("http_url_to_repo")?.as_str()?.to_owned();
    let ssh = value
        .get("ssh_url_to_repo")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let badge = match value.get("visibility").and_then(Value::as_str) {
        Some("internal") => "internal".into(),
        Some("private") => "private".into(),
        _ => String::new(),
    };
    Some(Repo {
        name,
        description,
        badge,
        https,
        ssh,
    })
}

pub fn parse_project(body: &str) -> Result<ProjectMeta, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned a project that is not JSON".to_owned())?;
    let id = value.get("id").and_then(Value::as_u64).ok_or_else(|| {
        gitlab_message(&value).unwrap_or_else(|| "GitLab returned no project id".into())
    })?;
    Ok(ProjectMeta {
        id,
        path: value
            .get("path_with_namespace")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        default_branch: value
            .get("default_branch")
            .and_then(Value::as_str)
            .unwrap_or("main")
            .to_owned(),
        web_url: value
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

pub fn parse_merge_requests(body: &str) -> Result<Vec<MergeRequest>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned merge requests that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned merge requests that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_merge_request).collect())
}

fn parse_diff_refs(value: &Value) -> Option<DiffRefs> {
    let refs = value.get("diff_refs")?;
    Some(DiffRefs {
        base_sha: refs.get("base_sha")?.as_str()?.to_owned(),
        head_sha: refs.get("head_sha")?.as_str()?.to_owned(),
        start_sha: refs.get("start_sha")?.as_str()?.to_owned(),
    })
}

fn string_list(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .or_else(|| v.get("username").and_then(Value::as_str))
                        .or_else(|| v.get("name").and_then(Value::as_str))
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_one_merge_request(value: &Value) -> Option<MergeRequest> {
    Some(MergeRequest {
        iid: value.get("iid")?.as_u64()?,
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        description: value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        state: value
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("opened")
            .to_owned(),
        source: value
            .get("source_branch")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        target: value
            .get("target_branch")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        web_url: value
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        draft: value
            .get("draft")
            .or_else(|| value.get("work_in_progress"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        author: value
            .get("author")
            .and_then(|a| a.get("name").or_else(|| a.get("username")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        labels: string_list(value, "labels"),
        assignees: string_list(value, "assignees"),
        reviewers: string_list(value, "reviewers"),
        has_conflicts: value
            .get("has_conflicts")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        blocking_discussions_resolved: value
            .get("blocking_discussions_resolved")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        detailed_merge_status: value
            .get("detailed_merge_status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        pipeline_status: value
            .get("head_pipeline")
            .or_else(|| value.get("pipeline"))
            .and_then(|p| p.get("status"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        diff_refs: parse_diff_refs(value),
        sha: value
            .get("sha")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        updated_at: value
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

pub fn parse_mr_changes(body: &str) -> Result<(Option<DiffRefs>, Vec<MrChange>), String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned MR changes that are not JSON".to_owned())?;
    let refs = parse_diff_refs(&value);
    let Some(items) = value.get("changes").and_then(Value::as_array) else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned MR changes without a changes list".into()));
    };
    let changes = items
        .iter()
        .map(|c| MrChange {
            old_path: c
                .get("old_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            new_path: c
                .get("new_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            new_file: c.get("new_file").and_then(Value::as_bool).unwrap_or(false),
            renamed_file: c
                .get("renamed_file")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            deleted_file: c
                .get("deleted_file")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            diff: c
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        })
        .collect();
    Ok((refs, changes))
}

pub fn parse_discussions(body: &str) -> Result<Vec<Discussion>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned discussions that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned discussions that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_discussion).collect())
}

fn parse_one_discussion(value: &Value) -> Option<Discussion> {
    let id = value.get("id")?.as_str()?.to_owned();
    let individual_note = value
        .get("individual_note")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let notes = value
        .get("notes")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_note).collect())
        .unwrap_or_default();
    Some(Discussion {
        id,
        individual_note,
        notes,
    })
}

fn parse_note(value: &Value) -> Option<Note> {
    let id = value.get("id")?.as_u64()?;
    let author = value
        .get("author")
        .and_then(|a| a.get("name").or_else(|| a.get("username")))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let body = value
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let system = value
        .get("system")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let resolvable = value
        .get("resolvable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let resolved = value
        .get("resolved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let position = value.get("position").and_then(|p| {
        if !p.is_object() {
            return None;
        }
        Some(NotePosition {
            old_path: p.get("old_path").and_then(Value::as_str).map(str::to_owned),
            new_path: p.get("new_path").and_then(Value::as_str).map(str::to_owned),
            old_line: p
                .get("old_line")
                .and_then(Value::as_u64)
                .map(|n| n as u32),
            new_line: p
                .get("new_line")
                .and_then(Value::as_u64)
                .map(|n| n as u32),
            base_sha: p.get("base_sha").and_then(Value::as_str).map(str::to_owned),
            head_sha: p.get("head_sha").and_then(Value::as_str).map(str::to_owned),
            start_sha: p
                .get("start_sha")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    });
    Some(Note {
        id,
        author,
        body,
        created_at,
        system,
        resolvable,
        resolved,
        position,
    })
}

pub fn parse_issues(body: &str) -> Result<Vec<Issue>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned issues that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned issues that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_issue).collect())
}

fn parse_one_issue(value: &Value) -> Option<Issue> {
    Some(Issue {
        iid: value.get("iid")?.as_u64()?,
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        description: value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        state: value
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("opened")
            .to_owned(),
        author: value
            .get("author")
            .and_then(|a| a.get("name").or_else(|| a.get("username")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        labels: string_list(value, "labels"),
        assignees: string_list(value, "assignees"),
        web_url: value
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        updated_at: value
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

pub fn parse_pipelines(body: &str) -> Result<Vec<Pipeline>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned pipelines that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned pipelines that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_pipeline).collect())
}

fn parse_one_pipeline(value: &Value) -> Option<Pipeline> {
    Some(Pipeline {
        id: value.get("id")?.as_u64()?,
        status: value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        git_ref: value
            .get("ref")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        sha: value
            .get("sha")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        web_url: value
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        created_at: value
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

pub fn parse_jobs(body: &str) -> Result<Vec<Job>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| "GitLab returned jobs that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned jobs that are not a list".into()));
    };
    Ok(items.iter().filter_map(parse_one_job).collect())
}

fn parse_one_job(value: &Value) -> Option<Job> {
    Some(Job {
        id: value.get("id")?.as_u64()?,
        name: value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        stage: value
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        status: value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        web_url: value
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        duration: value
            .get("duration")
            .and_then(Value::as_f64)
            .map(|d| d.round().max(0.0) as u64),
        allow_failure: value
            .get("allow_failure")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        has_artifacts: value
            .get("artifacts_file")
            .is_some_and(|v| v.is_object())
            || value
                .get("artifacts")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
    })
}

/// Verifies connectivity and token validity by calling `GET /api/v4/user`.
/// Returns `(username, display_name)`.
pub fn current_user(server: &ResolvedServer) -> Result<(String, String), String> {
    let value = send(server, "GET", "/user", None)?;
    let username = value
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&username)
        .to_owned();
    if username.is_empty() {
        return Err("GitLab /user response did not include a username.".into());
    }
    Ok((username, name))
}

/// Fetches the JUnit test report for a pipeline (`GET /projects/:id/pipelines/:pipeline_id/test_report`).
pub fn pipeline_test_report(
    server: &ResolvedServer,
    project_id: u64,
    pipeline_id: u64,
) -> Result<TestReport, String> {
    let value = send(
        server,
        "GET",
        &format!("/projects/{project_id}/pipelines/{pipeline_id}/test_report"),
        None,
    )?;
    let mut failures = Vec::new();
    if let Some(suites) = value.get("test_suites").and_then(Value::as_array) {
        for suite in suites {
            let suite_name = suite
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("suite")
                .to_owned();
            if let Some(cases) = suite.get("test_cases").and_then(Value::as_array) {
                for case in cases {
                    let status = case.get("status").and_then(Value::as_str).unwrap_or("");
                    if status == "failed" || status == "error" {
                        failures.push(TestCaseFailure {
                            suite: suite_name.clone(),
                            classname: case
                                .get("classname")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            name: case
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("test")
                                .to_owned(),
                            file: case
                                .get("file")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            system_output: case
                                .get("system_output")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                        });
                    }
                }
            }
        }
    }
    Ok(TestReport {
        total_count: value.get("total_count").and_then(Value::as_u64).unwrap_or(0),
        success_count: value
            .get("success_count")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        failed_count: value
            .get("failed_count")
            .and_then(Value::as_u64)
            .unwrap_or(failures.len() as u64),
        skipped_count: value
            .get("skipped_count")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        error_count: value.get("error_count").and_then(Value::as_u64).unwrap_or(0),
        failures,
    })
}

/// Lists project CI/CD variables (metadata only; values are never displayed for masked variables).
pub fn ci_variables(server: &ResolvedServer, project_id: u64) -> Result<Vec<CiVariable>, String> {
    let value = send(
        server,
        "GET",
        &format!("/projects/{project_id}/variables?per_page=100"),
        None,
    )?;
    let Some(items) = value.as_array() else {
        return Err("GitLab returned CI variables that are not a list".into());
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(CiVariable {
                key: v.get("key")?.as_str()?.to_owned(),
                environment_scope: v
                    .get("environment_scope")
                    .and_then(Value::as_str)
                    .unwrap_or("*")
                    .to_owned(),
                protected: v
                    .get("protected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                masked: v.get("masked").and_then(Value::as_bool).unwrap_or(false),
                variable_type: v
                    .get("variable_type")
                    .and_then(Value::as_str)
                    .unwrap_or("env_var")
                    .to_owned(),
            })
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub fn upsert_ci_variable(
    server: &ResolvedServer,
    project_id: u64,
    key: &str,
    value: &str,
    environment_scope: &str,
    protected: bool,
    masked: bool,
    exists: bool,
) -> Result<(), String> {
    let body = json!({
        "key": key,
        "value": value,
        "environment_scope": environment_scope,
        "protected": protected,
        "masked": masked,
    })
    .to_string();
    let (method, path) = if exists {
        (
            "PUT",
            format!(
                "/projects/{project_id}/variables/{}",
                git::encode_component(key)
            ),
        )
    } else {
        ("POST", format!("/projects/{project_id}/variables"))
    };
    let _ = send(server, method, &path, Some(body.into_bytes()))?;
    Ok(())
}

/// Lists protected branch rules for a project (`GET /projects/:id/protected_branches`).
pub fn protected_branches(
    server: &ResolvedServer,
    project_id: u64,
) -> Result<Vec<ProtectedBranch>, String> {
    let value = send(
        server,
        "GET",
        &format!("/projects/{project_id}/protected_branches?per_page=100"),
        None,
    )?;
    let Some(items) = value.as_array() else {
        return Err("GitLab returned protected branches that are not a list".into());
    };
    let describe_levels = |v: &Value, field: &str| -> String {
        v.get(field)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        item.get("access_level_description")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| {
                                item.get("access_level")
                                    .and_then(Value::as_u64)
                                    .map(|lvl| match lvl {
                                        0 => "No one".into(),
                                        30 => "Developers + Maintainers".into(),
                                        40 => "Maintainers".into(),
                                        60 => "Admins".into(),
                                        other => format!("Level {other}"),
                                    })
                            })
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Default".into())
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(ProtectedBranch {
                name: v.get("name")?.as_str()?.to_owned(),
                push_access: describe_levels(v, "push_access_levels"),
                merge_access: describe_levels(v, "merge_access_levels"),
                allow_force_push: v
                    .get("allow_force_push")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                code_owner_approval_required: v
                    .get("code_owner_approval_required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect())
}

/// Lists project Wiki pages (`GET /projects/:id/wikis?with_content=0`).
pub fn wiki_pages(server: &ResolvedServer, project_id: u64) -> Result<Vec<WikiPage>, String> {
    let value = send(
        server,
        "GET",
        &format!("/projects/{project_id}/wikis?with_content=0"),
        None,
    )?;
    let Some(items) = value.as_array() else {
        return Err("GitLab returned wiki pages that are not a list".into());
    };
    Ok(items
        .iter()
        .filter_map(|v| {
            Some(WikiPage {
                slug: v.get("slug")?.as_str()?.to_owned(),
                title: v
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                format: v
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("markdown")
                    .to_owned(),
                content: v
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

/// Fetches a single Wiki page with content (`GET /projects/:id/wikis/:slug`).
pub fn wiki_page(
    server: &ResolvedServer,
    project_id: u64,
    slug: &str,
) -> Result<WikiPage, String> {
    let value = send(
        server,
        "GET",
        &format!(
            "/projects/{project_id}/wikis/{}",
            git::encode_component(slug)
        ),
        None,
    )?;
    Ok(WikiPage {
        slug: value
            .get("slug")
            .and_then(Value::as_str)
            .unwrap_or(slug)
            .to_owned(),
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(slug)
            .to_owned(),
        format: value
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("markdown")
            .to_owned(),
        content: value
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

/// Creates a new branch on GitLab (`POST /projects/:id/repository/branches`).
pub fn create_branch(
    server: &ResolvedServer,
    project_id: u64,
    branch: &str,
    from_ref: &str,
) -> Result<(), String> {
    let body = json!({
        "branch": branch,
        "ref": from_ref,
    })
    .to_string();
    let _ = send(
        server,
        "POST",
        &format!("/projects/{project_id}/repository/branches"),
        Some(body.into_bytes()),
    )?;
    Ok(())
}

fn next_page(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-next-page"))
        .map(|(_, v)| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn get(server: &ResolvedServer, path: &str) -> Result<String, String> {
    let (body, _) = get_with_headers(server, path)?;
    Ok(body)
}

fn get_with_headers(
    server: &ResolvedServer,
    path: &str,
) -> Result<(String, Vec<(String, String)>), String> {
    let (status, body, headers) = call(server, "GET", path, None)?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &body));
    }
    Ok((body, headers))
}

fn send(
    server: &ResolvedServer,
    method: &str,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<Value, String> {
    let (status, text, _) = call(server, method, path, body)?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &text));
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text)
        .map_err(|_| "GitLab returned a response that is not JSON".to_owned())
}

type HttpCallResult = Result<(u16, String, Vec<(String, String)>), String>;

fn call(
    server: &ResolvedServer,
    method: &str,
    path: &str,
    body: Option<Vec<u8>>,
) -> HttpCallResult {
    let mut headers = vec![("Content-Type".into(), "application/json".into())];
    match &server.auth {
        crate::accounts::ServerAuth::Bound(binding) => {
            if !git::is_https_origin(&server.remote.web) {
                return Err(format!(
                    "Refused to send a GitLab token over plain HTTP ({}). Configure {} instead.",
                    server.remote.web,
                    git::suggest_https_origin(&server.remote.web)
                ));
            }
            if !git::same_origin(&binding.origin, &server.remote.web) {
                return Err(format!(
                    "Refused to send credentials bound to {} to {}.",
                    binding.origin, server.remote.web
                ));
            }
            if !host::secret_is_set(&binding.secret_name) {
                return Err(format!(
                    "Enter a GitLab personal access token for {} in Settings › Plugins › GitLab.",
                    server.remote.web
                ));
            }
            headers.push(("PRIVATE-TOKEN".into(), binding.placeholder.clone()));
        }
        crate::accounts::ServerAuth::Missing => {
            return Err(format!(
                "No GitLab personal access token bound to {}. Add an account for this server in GitLab: Manage Accounts.",
                server.remote.web
            ));
        }
        crate::accounts::ServerAuth::Anonymous => {
            if !method.eq_ignore_ascii_case("GET") {
                return Err(format!(
                    "Add a GitLab account for {} before making changes.",
                    server.remote.web
                ));
            }
        }
    }
    let request = HttpRequest {
        method: method.into(),
        url: format!("{}/api/v4{path}", server.remote.web),
        headers,
        body,
        timeout_ms: Some(20_000),
    };
    let response = host::fetch(&request).map_err(|e| e.to_string())?;
    Ok((response.status, response.text(), response.headers))
}

fn http_error(status: u16, body: &str) -> String {
    if status == 401 {
        return "GitLab rejected the access token. It needs the api and read_user scopes.".into();
    }
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(message) = gitlab_message(&value) {
            return format!("GitLab returned {status}: {message}");
        }
    format!("GitLab returned {status}")
}

fn gitlab_message(value: &Value) -> Option<String> {
    match value.get("message")? {
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => Some(
            map.iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_projects_and_rejects_an_error_object() {
        let repos = parse_projects(
            r#"[{"path_with_namespace":"acme/app","description":"Payments","visibility":"private","http_url_to_repo":"https://gitlab.example.com/acme/app.git","ssh_url_to_repo":"git@gitlab.example.com:acme/app.git"}]"#,
        )
        .unwrap();
        assert_eq!(repos[0].name, "acme/app");
        assert_eq!(repos[0].badge, "private");
        assert!(parse_projects(r#"{"message":"401 Unauthorized"}"#).is_err());
    }

    #[test]
    fn reads_merge_requests_issues_pipelines_and_jobs() {
        let mrs = parse_merge_requests(r#"[{"iid":7,"title":"Fix","source_branch":"fix","target_branch":"main","web_url":"https://gitlab.example.com/acme/app/-/merge_requests/7","draft":true,"labels":["bug"],"head_pipeline":{"status":"running"}}]"#).unwrap();
        assert_eq!(mrs[0].iid, 7);
        assert!(mrs[0].draft);
        assert_eq!(mrs[0].labels, ["bug"]);
        assert_eq!(mrs[0].pipeline_status.as_deref(), Some("running"));

        let issues = parse_issues(r#"[{"iid":3,"title":"Bug","web_url":"https://gitlab.example.com/acme/app/-/issues/3","state":"opened"}]"#).unwrap();
        assert_eq!(issues[0].iid, 3);
        let pipes = parse_pipelines(r#"[{"id":9,"status":"success","ref":"main","web_url":"https://gitlab.example.com/acme/app/-/pipelines/9"}]"#).unwrap();
        assert_eq!(pipes[0].status, "success");
        let jobs = parse_jobs(r#"[{"id":42,"name":"test","stage":"verify","status":"failed","web_url":"https://gitlab.example.com/acme/app/-/jobs/42","duration":12.4}]"#).unwrap();
        assert_eq!(jobs[0].id, 42);
        assert_eq!(jobs[0].duration, Some(12));
    }

    #[test]
    fn reads_changes_and_discussions() {
        let (refs, changes) = parse_mr_changes(
            r#"{"diff_refs":{"base_sha":"aaa","head_sha":"bbb","start_sha":"ccc"},"changes":[{"old_path":"src/a.rs","new_path":"src/a.rs","new_file":false,"renamed_file":false,"deleted_file":false,"diff":"@@ -1 +1 @@\n-old\n+new\n"}]}"#,
        )
        .unwrap();
        assert_eq!(refs.unwrap().head_sha, "bbb");
        assert_eq!(changes[0].status(), "modified");

        let discussions = parse_discussions(
            r#"[{"id":"d1","individual_note":false,"notes":[{"id":1,"author":{"name":"Alice"},"body":"Nit","created_at":"2026-01-01","system":false,"resolvable":true,"resolved":false,"position":{"old_path":"src/a.rs","new_path":"src/a.rs","new_line":5}}]}]"#,
        )
        .unwrap();
        assert_eq!(discussions[0].id, "d1");
        assert_eq!(discussions[0].notes[0].position.as_ref().unwrap().new_line, Some(5));
    }
}
