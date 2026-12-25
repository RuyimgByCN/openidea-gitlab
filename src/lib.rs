//! GitLab.com and self-managed GitLab for OpenIDEA (Plugin API 1.26).
//!
//! Features:
//! - Multi-instance GitLab accounts (`secretGroups` + `storage`) with automatic remote matching
//! - Clone source (`cloneSources/gitlab`)
//! - Merge requests: list/filter/badge, rich detail web tab, native `change-review` file tree,
//!   inline diff review comments (`open_review_diff` / `open_review_diff_at`), create with
//!   `pick_search` (branches, reviewers, assignees, labels), checkout, approve/unapprove,
//!   merge with squash/delete/MWPS options, draft toggle, close/reopen, revision comparison
//! - Pipelines: expandable Stage → Job tree, in-IDE job trace viewer (`open_content_tab` +
//!   `output` channel), retry/cancel/play job & pipeline, run new pipeline, background polling
//!   with `events.schedule` + detached task (`tasks.begin-detached`)
//! - Issues: list/filter, rich detail web tab, create with description/labels/assignees/milestone,
//!   comment, close/reopen
//! - Git Log (`git.log.context`), Branch (`git.branch.context`), and Status Bar menus

#![recursion_limit = "256"]

mod accounts;
mod api;
mod editor_extras;
mod git;
mod review;

use std::collections::{BTreeMap, HashMap, HashSet};

use openidea_plugin::commit::{CommitChecks, CommitProblem};
use openidea_plugin::host::{self, Invocation, Task};
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::views::{
    Body, Button, ListItem, TabBadge, TabPlacement, TreeItem, View, ViewEvent, Views, WebTab,
};
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::providers::{CompletionItem, Providers};
use openidea_plugin::{
    CommitDraft, ContentAction, ContentTab, ContentTabAction, ContentTabReply, ContextValue, Error,
    Event, EventKind, FileKind, HoverAction, HoverActions, Location, McpProvider,
    NotificationAction, NotificationLevel, PickItem, PickPage, Plugin, Position, Range, ReviewSide,
    RevisionComparison, StatusItem, StatusMenuEntry, TextEdit, register_plugin,
};
use serde_json::{Value, json};

use crate::accounts::ResolvedServer;
use crate::review::{ActiveMrReview, MR_CHANGES_VIEW};

const CLONE_VIEW: &str = "cloneSources/gitlab";
const MR_VIEW: &str = "merge-requests";
const PIPE_VIEW: &str = "pipelines";
const ISSUE_VIEW: &str = "issues";
const TODO_VIEW: &str = "todos";
const DETAIL_TAB: &str = "detail";
const CREATE_MR_TAB: &str = "create-mr";
const ACCOUNTS_TAB: &str = "accounts";
const ACCOUNTS_TAB_KEY: &str = "gitlab-accounts";
const STATUS_ID: &str = "branch-mr";
const POLL_TIMER_ID: &str = "gitlab-pipeline-poll";
const JOB_TAIL_TIMER_ID: &str = "gitlab-job-tail";
const POLL_TASK_ID: &str = "gitlab-pipeline-watch";
const OUTPUT_CHANNEL: &str = "GitLab CI";

const STORAGE_MR_STATE: &str = "filter:mr:state";
const STORAGE_MR_SCOPE: &str = "filter:mr:scope";
const STORAGE_ISSUE_STATE: &str = "filter:issue:state";
const STORAGE_ISSUE_SCOPE: &str = "filter:issue:scope";
const STORAGE_PIPE_BRANCH_ONLY: &str = "filter:pipe:branch-only";
const STORAGE_CLONE_PROTOCOL: &str = "clone:protocol";

#[derive(Clone, Debug)]
struct JobLogContext {
    server: ResolvedServer,
    project_id: u64,
    job_id: u64,
    web_url: String,
    last_len: usize,
}

#[derive(Clone, Debug)]
struct WatchedPipeline {
    server: ResolvedServer,
    project_id: u64,
    pipeline_id: u64,
    git_ref: String,
    web_url: String,
}

pub struct Gitlab {
    repos: Option<Vec<api::Repo>>,
    truncated: bool,
    /// Per-view item key -> web URL map (prevents views from overwriting each other).
    view_links: HashMap<String, HashMap<String, String>>,
    /// Cached `ProjectMeta` keyed by `(server_web, project_path)`.
    meta_cache: HashMap<(String, String), api::ProjectMeta>,
    selected_mr: Option<u64>,
    selected_issue: Option<u64>,
    selected_pipeline: Option<u64>,
    selected_job: Option<u64>,
    selected_todo: Option<u64>,
    todos_cache: Vec<api::TodoItem>,
    /// Tracks last `(project_root, branch)` auto-checked for MR review mode to avoid redundant fetches.
    last_auto_review_branch: Option<(String, String)>,
    /// Tracks unconfigured remote hosts already prompted in this session to avoid notification spam.
    prompted_hosts: HashSet<String>,
    expanded_pipelines: HashSet<u64>,
    pipeline_jobs: HashMap<u64, Vec<api::Job>>,
    job_logs: HashMap<String, JobLogContext>,
    tailed_job_key: Option<String>,
    /// Tracks `(server, project_id)` per open MR/Issue web tab key so external/pinned MRs work.
    detail_tabs: HashMap<String, (ResolvedServer, u64)>,
    watched_pipeline: Option<WatchedPipeline>,
    poll_task: Option<Task>,
    mr_state: String,
    mr_scope: String,
    issue_state: String,
    issue_scope: String,
    pipe_branch_only: bool,
}

impl Default for Gitlab {
    fn default() -> Self {
        Self {
            repos: None,
            truncated: false,
            view_links: HashMap::new(),
            meta_cache: HashMap::new(),
            selected_mr: None,
            selected_issue: None,
            selected_pipeline: None,
            selected_job: None,
            selected_todo: None,
            todos_cache: Vec::new(),
            last_auto_review_branch: None,
            prompted_hosts: HashSet::new(),
            expanded_pipelines: HashSet::new(),
            pipeline_jobs: HashMap::new(),
            job_logs: HashMap::new(),
            tailed_job_key: None,
            detail_tabs: HashMap::new(),
            watched_pipeline: None,
            poll_task: None,
            mr_state: "opened".into(),
            mr_scope: "all".into(),
            issue_state: "opened".into(),
            issue_scope: "all".into(),
            pipe_branch_only: false,
        }
    }
}

register_plugin!(Gitlab, views, commit_checks, search, hover_actions, providers, hover, mcp);

impl McpProvider for Gitlab {
    fn call(&mut self, tool: &str, arguments: &str, ctx: &Invocation) -> Result<String, Error> {
        let args: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        match tool {
            "list_merge_requests" => {
                let state = args
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("opened");
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let mrs = if query.is_empty() {
                    api::merge_requests(&work.server, meta.id, state, None, None)
                        .map_err(Error::from)?
                } else {
                    api::search_merge_requests(&work.server, meta.id, query, 20)
                        .map_err(Error::from)?
                };
                serde_json::to_string_pretty(&mrs).map_err(|e| Error::Failed(e.to_string()))
            }
            "get_mr_review" => {
                let unresolved_only = args
                    .get("unresolved_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let iid = match args.get("iid").and_then(Value::as_u64) {
                    Some(iid) => iid,
                    None => {
                        let branch = work.branch.as_deref().ok_or_else(|| {
                            Error::from("No iid provided and no active Git branch.")
                        })?;
                        let mrs = api::merge_requests(
                            &work.server,
                            meta.id,
                            "opened",
                            None,
                            Some(branch),
                        )
                        .map_err(Error::from)?;
                        mrs.first()
                            .map(|m| m.iid)
                            .ok_or_else(|| Error::NotFound(format!("No open MR for branch {branch}")))?
                    }
                };
                let mr = api::merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
                let (_, changes) =
                    api::mr_changes(&work.server, meta.id, iid).map_err(Error::from)?;
                let mut discussions =
                    api::mr_discussions(&work.server, meta.id, iid).unwrap_or_default();
                if unresolved_only {
                    discussions.retain(|d| {
                        d.notes.iter().any(|n| n.resolvable)
                            && d.notes.iter().filter(|n| n.resolvable).any(|n| !n.resolved)
                    });
                }
                serde_json::to_string_pretty(&json!({
                    "merge_request": mr,
                    "changed_files": changes.iter().map(|c| json!({
                        "path": c.display_path(),
                        "status": c.status(),
                        "diff": c.diff,
                    })).collect::<Vec<_>>(),
                    "discussions": discussions,
                }))
                .map_err(|e| Error::Failed(e.to_string()))
            }
            "get_failed_job_log" => {
                let pipeline_id = match args.get("pipeline_id").and_then(Value::as_u64) {
                    Some(id) => id,
                    None => {
                        let pipes =
                            api::pipelines(&work.server, meta.id, work.branch.as_deref())
                                .map_err(Error::from)?;
                        pipes
                            .first()
                            .map(|p| p.id)
                            .ok_or_else(|| Error::NotFound("No pipeline found".into()))?
                    }
                };
                let jobs =
                    api::pipeline_jobs(&work.server, meta.id, pipeline_id).map_err(Error::from)?;
                let wanted = args.get("job_name").and_then(Value::as_str);
                let job = match wanted {
                    Some(name) => jobs.into_iter().find(|j| j.name == name),
                    None => jobs
                        .into_iter()
                        .find(|j| j.status == "failed")
                        .or(None),
                }
                .ok_or_else(|| Error::NotFound("No matching or failed job found".into()))?;
                let trace =
                    api::job_trace(&work.server, meta.id, job.id).map_err(Error::from)?;
                let tail: String = trace
                    .chars()
                    .rev()
                    .take(16_000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                serde_json::to_string_pretty(&json!({
                    "pipeline_id": pipeline_id,
                    "job": job,
                    "trace_tail": tail,
                }))
                .map_err(|e| Error::Failed(e.to_string()))
            }
            "search_issues" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let (issues, _) =
                    api::search_issues(&work.server, meta.id, query, 1).map_err(Error::from)?;
                serde_json::to_string_pretty(&issues).map_err(|e| Error::Failed(e.to_string()))
            }
            "add_mr_draft_note" => {
                let note = args
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Invalid("note is required".into()))?;
                let iid = match args.get("iid").and_then(Value::as_u64) {
                    Some(iid) => iid,
                    None => {
                        let branch = work.branch.as_deref().ok_or_else(|| {
                            Error::from("No iid provided and no active Git branch.")
                        })?;
                        let mrs = api::merge_requests(
                            &work.server,
                            meta.id,
                            "opened",
                            None,
                            Some(branch),
                        )
                        .map_err(Error::from)?;
                        mrs.first()
                            .map(|m| m.iid)
                            .ok_or_else(|| Error::NotFound(format!("No open MR for branch {branch}")))?
                    }
                };
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(clean_relative);
                let line = args.get("line").and_then(Value::as_u64).map(|n| n as u32);
                let draft = if let (Some(p), Some(l)) = (path.as_deref(), line) {
                    let mr =
                        api::merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
                    let refs = mr.diff_refs.ok_or_else(|| {
                        Error::Failed("MR has no diff_refs for positioned draft note".into())
                    })?;
                    api::create_draft_note(
                        &work.server,
                        meta.id,
                        iid,
                        note,
                        Some(&refs),
                        Some(p),
                        Some(p),
                        None,
                        Some(l),
                    )
                    .map_err(Error::from)?
                } else {
                    api::create_draft_note(
                        &work.server,
                        meta.id,
                        iid,
                        note,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .map_err(Error::from)?
                };
                serde_json::to_string_pretty(&json!({
                    "mr_iid": iid,
                    "draft_note": draft,
                    "status": "saved_as_pending_draft",
                }))
                .map_err(|e| Error::Failed(e.to_string()))
            }
            "get_mr_pipeline_summary" => {
                let iid = match args.get("iid").and_then(Value::as_u64) {
                    Some(iid) => iid,
                    None => {
                        let branch = work.branch.as_deref().ok_or_else(|| {
                            Error::from("No iid provided and no active Git branch.")
                        })?;
                        let mrs = api::merge_requests(
                            &work.server,
                            meta.id,
                            "opened",
                            None,
                            Some(branch),
                        )
                        .map_err(Error::from)?;
                        mrs.first()
                            .map(|m| m.iid)
                            .ok_or_else(|| Error::NotFound(format!("No open MR for branch {branch}")))?
                    }
                };
                let mr = api::merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
                let approvals = api::mr_approvals(&work.server, meta.id, iid).ok();
                let pipes =
                    api::pipelines(&work.server, meta.id, Some(&mr.source)).unwrap_or_default();
                let latest_pipeline = pipes.first().cloned();
                let (failed_jobs, test_report) = if let Some(ref pipe) = latest_pipeline {
                    let jobs = api::pipeline_jobs(&work.server, meta.id, pipe.id)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|j| j.status == "failed")
                        .collect::<Vec<_>>();
                    let report = api::pipeline_test_report(&work.server, meta.id, pipe.id).ok();
                    (jobs, report)
                } else {
                    (Vec::new(), None)
                };
                serde_json::to_string_pretty(&json!({
                    "iid": mr.iid,
                    "title": mr.title,
                    "state": mr.state,
                    "blocking_reasons": mr.blocking_reasons(),
                    "approvals": approvals,
                    "latest_pipeline": latest_pipeline,
                    "failed_jobs": failed_jobs,
                    "test_report": test_report,
                }))
                .map_err(|e| Error::Failed(e.to_string()))
            }
            "list_unresolved_threads" => {
                let iid = match args.get("iid").and_then(Value::as_u64) {
                    Some(iid) => iid,
                    None => {
                        let branch = work.branch.as_deref().ok_or_else(|| {
                            Error::from("No iid provided and no active Git branch.")
                        })?;
                        let mrs = api::merge_requests(
                            &work.server,
                            meta.id,
                            "opened",
                            None,
                            Some(branch),
                        )
                        .map_err(Error::from)?;
                        mrs.first()
                            .map(|m| m.iid)
                            .ok_or_else(|| Error::NotFound(format!("No open MR for branch {branch}")))?
                    }
                };
                let discussions =
                    api::mr_discussions(&work.server, meta.id, iid).map_err(Error::from)?;
                let unresolved: Vec<Value> = discussions
                    .into_iter()
                    .filter(|d| {
                        d.notes.iter().any(|n| n.resolvable)
                            && d.notes.iter().filter(|n| n.resolvable).any(|n| !n.resolved)
                    })
                    .map(|d| {
                        let pos = d.notes.first().and_then(|n| n.position.as_ref());
                        json!({
                            "discussion_id": d.id,
                            "file": pos.and_then(|p| p.new_path.as_deref().or(p.old_path.as_deref())),
                            "line": pos.and_then(|p| p.new_line.or(p.old_line)),
                            "notes": d.notes.iter().map(|n| json!({
                                "author": n.author,
                                "body": n.body,
                                "resolved": n.resolved,
                            })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                serde_json::to_string_pretty(&json!({
                    "mr_iid": iid,
                    "unresolved_count": unresolved.len(),
                    "threads": unresolved,
                }))
                .map_err(|e| Error::Failed(e.to_string()))
            }
            _ => Err(Error::NotFound(format!("mcp tool {tool}"))),
        }
    }
}

impl CommitChecks for Gitlab {
    fn check(
        &mut self,
        check: &str,
        draft: &CommitDraft,
        ctx: &Invocation,
    ) -> Result<Vec<CommitProblem>, Error> {
        if check != "gitlab-ci-lint" {
            return Ok(Vec::new());
        }
        let ci_changes: Vec<_> = draft
            .changes
            .iter()
            .filter(|c| c.status != "deleted" && editor_extras::is_gitlab_ci_path(&c.path))
            .collect();
        if ci_changes.is_empty() {
            return Ok(Vec::new());
        }
        let Ok(work) = work(ctx) else {
            return Ok(Vec::new());
        };
        if !work.server.token_ready() {
            return Ok(Vec::new());
        }
        let meta = self.get_meta(&work)?;
        let Some(project) = ctx.project() else {
            return Ok(Vec::new());
        };
        let mut problems = Vec::new();
        for change in ci_changes {
            let Ok(content) = project.read_file(&change.path) else {
                continue;
            };
            let result = api::ci_lint(&work.server, meta.id, &content).map_err(Error::from)?;
            if !result.valid {
                for err in result.errors {
                    problems.push(CommitProblem::new(err).at(Location {
                        path: change.path.clone(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 1)),
                    }));
                }
            }
        }
        Ok(problems)
    }
}

impl SearchProvider for Gitlab {
    fn search(
        &mut self,
        category: &str,
        query: &str,
        limit: u32,
        ctx: &Invocation,
    ) -> Result<SearchPage, Error> {
        if category != "gitlab" || limit == 0 {
            return Ok(SearchPage::default());
        }
        let Ok(work) = work(ctx) else {
            return Ok(SearchPage::default());
        };
        if !work.server.token_ready() {
            return Ok(SearchPage::default());
        }
        let Ok(meta) = self.get_meta(&work) else {
            return Ok(SearchPage::default());
        };
        let half = (limit / 2).max(1);
        let mut items = Vec::new();
        if let Ok(mrs) = api::search_merge_requests(&work.server, meta.id, query, half) {
            for mr in mrs {
                items.push(SearchItem {
                    id: format!("mr:{}", mr.iid),
                    title: format!("!{} {}", mr.iid, mr.title),
                    description: Some(format!(
                        "{} · {} → {}",
                        mr.state, mr.source, mr.target
                    )),
                    target: SearchTarget::Command {
                        id: "open-merge-request-detail".into(),
                        arg: Some(format!("mr:{}", mr.iid)),
                    },
                });
            }
        }
        if let Ok((issues, _)) = api::search_issues(&work.server, meta.id, query, 1) {
            for issue in issues.into_iter().take(half as usize) {
                items.push(SearchItem {
                    id: format!("issue:{}", issue.iid),
                    title: format!("#{} {}", issue.iid, issue.title),
                    description: Some(issue.state),
                    target: SearchTarget::Command {
                        id: "open-issue-detail".into(),
                        arg: Some(format!("issue:{}", issue.iid)),
                    },
                });
            }
        }
        items.truncate(limit as usize);
        Ok(SearchPage {
            items,
            has_more: false,
        })
    }
}

impl HoverActions for Gitlab {
    fn hover_actions(&mut self, doc: &openidea_plugin::providers::Document) -> Vec<HoverAction> {
        editor_extras::ci_hover_actions(&doc.path, &doc.text)
    }
}

impl Providers for Gitlab {
    fn completion(
        &mut self,
        doc: &openidea_plugin::providers::Document,
        at: Position,
        _trigger: Option<&str>,
    ) -> Vec<CompletionItem> {
        editor_extras::ci_completions(&doc.path, &doc.text, at)
    }

    fn definition(
        &mut self,
        doc: &openidea_plugin::providers::Document,
        at: Position,
    ) -> Vec<Location> {
        editor_extras::ci_definition(&doc.path, &doc.text, at)
    }
}

impl HoverProvider for Gitlab {
    fn hover(
        &mut self,
        doc: &openidea_plugin::providers::Document,
        at: Position,
    ) -> Option<Hover> {
        editor_extras::ci_hover(&doc.path, &doc.text, at)
    }
}

impl Plugin for Gitlab {
    fn activate(&mut self, ctx: &openidea_plugin::Context) -> Result<(), Error> {
        self.load_filters();
        if ctx.has("events") {
            let _ = host::subscribe(EventKind::VcsChanged);
            let _ = host::subscribe(EventKind::SettingsChanged);
            let _ = host::subscribe(EventKind::DiffReviewAction);
            let _ = host::subscribe(EventKind::ContentTabAction);
            let _ = host::subscribe(EventKind::FileOpened);
            let _ = host::subscribe(EventKind::FileSaved);
        }
        if let Ok(projects) = host::projects() {
            for project in projects {
                if let Ok(remotes) = project.vcs_remotes() {
                    self.maybe_prompt_detected_remote_for_remotes(&remotes);
                }
            }
        }
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "open-on-gitlab" => self.open_on_gitlab(ctx, false),
            "copy-link" => self.open_on_gitlab(ctx, true),
            "open-commit-on-gitlab" => self.commit_action(ctx, false),
            "copy-commit-link" => self.commit_action(ctx, true),
            "show-commit-merge-requests" => self.show_commit_mrs(ctx),
            "create-mr-for-branch" => self.create_mr_for_branch(ctx),
            "open-branch-on-gitlab" => self.open_branch_on_gitlab(ctx),
            "create-merge-request" => self.create_merge_request(ctx, None),
            "create-merge-request-form" => self.open_create_mr_form(ctx),
            "open-merge-request-detail" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.open_mr_detail_tab(ctx, iid)?;
                Ok(None)
            }
            "review-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.start_mr_review(ctx, iid)?;
                Ok(None)
            }
            "compare-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.compare_mr_revisions(ctx, iid)?;
                Ok(None)
            }
            "checkout-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.checkout(ctx, iid)
            }
            "checkout-mr-worktree" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.checkout_worktree(ctx, iid)
            }
            "open-mr-by-url" => self.open_mr_by_url(ctx),
            "select-remote" => self.select_remote(ctx),
            "next-unresolved-thread" => self.step_thread(true),
            "prev-unresolved-thread" => self.step_thread(false),
            "toggle-pending-review" => self.toggle_pending_review(),
            "submit-pending-review" => self.submit_pending_review(ctx, arg),
            "discard-pending-review" => self.discard_pending_review(ctx, arg),
            "approve-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.approve_mr(ctx, iid)
            }
            "unapprove-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.unapprove_mr(ctx, iid)
            }
            "merge-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.merge_mr(ctx, iid)
            }
            "rebase-merge-request" => {
                let iid = self.resolve_mr_iid(ctx, arg)?;
                self.rebase_mr(ctx, iid)
            }
            "filter-merge-requests" => self.filter_merge_requests(),
            "open-item-in-browser" => self.open_item_in_browser(arg),
            "open-external-url" => {
                if let Some(url) = arg {
                    host::open_url(url)?;
                }
                Ok(None)
            }
            "copy-item-link" => self.copy_item_link(arg),
            "view-job-log" => {
                let job_id = self.resolve_job_id(arg)?;
                self.open_job_log(ctx, job_id)?;
                Ok(None)
            }
            "view-latest-job-log" => self.view_latest_job_log(ctx, arg),
            "open-job-artifacts" => self.open_job_artifacts(ctx, arg),
            "lint-gitlab-ci" => self.lint_gitlab_ci(ctx, false),
            "show-merged-gitlab-ci" => self.lint_gitlab_ci(ctx, true),
            "insert-issue-in-commit" => self.insert_issue_in_commit(ctx),
            "mark-todo-done" => self.mark_todo_done(ctx, arg),
            "mark-all-todos-done" => self.mark_all_todos_done(ctx),
            "browse-snippets" => self.browse_snippets(ctx),
            "show-releases" => self.show_releases(ctx),
            "create-release" => self.create_release(ctx),
            "show-environments" => self.show_environments(ctx),
            "oauth-login" => self.oauth_login(),
            "retry-pipeline-or-job" => self.retry_pipeline_or_job(ctx, arg),
            "cancel-pipeline-or-job" => self.cancel_pipeline_or_job(ctx, arg),
            "play-job" => self.play_job(ctx, arg),
            "run-pipeline" => self.run_pipeline(ctx),
            "run-pipeline-schedule" => self.run_pipeline_schedule(ctx),
            "browse-packages" => self.browse_packages(ctx),
            "browse-registry" => self.browse_registry(ctx),
            "watch-pipeline" => self.watch_pipeline(ctx, arg),
            "toggle-pipeline-branch-filter" => self.toggle_pipeline_branch_filter(),
            "open-issue-detail" => {
                let iid = self.resolve_issue_iid(ctx, arg)?;
                self.open_issue_detail_tab(ctx, iid)?;
                Ok(None)
            }
            "create-issue" => self.create_issue(ctx),
            "filter-issues" => self.filter_issues(),
            "create-snippet" => self.create_snippet(ctx),
            "share-project" => self.share_project(ctx),
            "create-token" => self.create_token(),
            "manage-accounts" => self.manage_accounts(ctx),
            "import-credentials" => self.import_credentials(ctx),
            "configure-detected-server" => self.configure_detected_server(ctx, arg),
            "test-connection" => self.test_connection(),
            "bind-legacy-token" => self.bind_legacy_token(ctx),
            "open-line-mr" => self.open_line_mr(ctx),
            "view-pipeline-test-report" => self.view_pipeline_test_report(ctx, arg),
            "manage-ci-variables" => self.manage_ci_variables(ctx),
            "show-protected-branches" => self.show_protected_branches(ctx),
            "create-mr-from-issue" => self.create_mr_from_issue(ctx, arg),
            "browse-wiki" => self.browse_wiki(ctx),
            "dismiss-server-prompt" => {
                if let Some(host_name) = arg {
                    accounts::dismiss_autoconfig(host_name);
                }
                Ok(None)
            }
            "open-settings" => {
                let _ = host::open_settings(arg.or(Some("#server")));
                Ok(None)
            }
            "open-permissions" => {
                let _ = host::open_permissions();
                Ok(None)
            }
            "show-merge-requests" => {
                host::reveal_view(MR_VIEW)?;
                Ok(None)
            }
            "show-pipelines" => {
                host::reveal_view(PIPE_VIEW)?;
                Ok(None)
            }
            "show-issues" => {
                host::reveal_view(ISSUE_VIEW)?;
                Ok(None)
            }
            "show-todos" => {
                host::reveal_view(TODO_VIEW)?;
                Ok(None)
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        for event in events {
            match event {
                Event::VcsChanged(_) => {
                    self.refresh_status(ctx);
                    self.auto_load_branch_mr_review(ctx);
                }
                Event::FileOpened(path) => {
                    self.decorate_open_file(path, ctx);
                    self.maybe_prompt_detected_remote(ctx);
                }
                Event::FileSaved(path) => {
                    self.decorate_open_file(path, ctx);
                    if editor_extras::is_gitlab_ci_path(path) {
                        let _ = self.lint_gitlab_ci_at(path, ctx, false);
                    }
                }
                Event::Timer(id) if id == POLL_TIMER_ID => {
                    self.poll_watched_pipeline(ctx);
                }
                Event::Timer(id) if id == JOB_TAIL_TIMER_ID => {
                    self.poll_tailed_job();
                }
                Event::Other { kind, data } if kind == "settings-changed" => {
                    self.repos = None;
                    self.meta_cache.clear();
                    review::clear_active_review();
                    host::refresh_view(MR_VIEW);
                    host::refresh_view(PIPE_VIEW);
                    host::refresh_view(ISSUE_VIEW);
                    self.refresh_status(ctx);
                }
                Event::Other { kind, data } if kind == "diff-review-action" => {
                    if let Ok(req) = serde_json::from_str::<openidea_plugin::DiffReviewEvent>(data)
                    {
                        review::handle_diff_review_event(&req);
                    }
                }
                Event::Other { kind, data } if kind == "content-tab-action" => {
                    if let Ok(req) = serde_json::from_str::<ContentTabAction>(data) {
                        self.handle_content_tab_action(&req);
                    }
                }
                Event::Other { kind, data } if kind == "task-cancelled"
                    && data.contains(POLL_TASK_ID) => {
                        self.stop_watching_pipeline();
                    }
                _ => {}
            }
        }
    }
}

impl Views for Gitlab {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<openidea_plugin::views::Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        match view {
            CLONE_VIEW => Ok(View::message("GitLab")),
            DETAIL_TAB | CREATE_MR_TAB | ACCOUNTS_TAB => Ok(View::message("GitLab")),
            MR_VIEW => self.render_merge_requests(ctx),
            PIPE_VIEW => self.render_pipelines(ctx),
            ISSUE_VIEW => self.render_issues(ctx),
            TODO_VIEW => self.render_todos(ctx),
            _ => Err(Error::NotFound(format!("view {view}"))),
        }
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view == CLONE_VIEW {
            if let ViewEvent::Message(text) = event {
                self.answer_clone_page(&text);
            }
            return Ok(());
        }
        if view == DETAIL_TAB {
            if let Some(msg) = event.tab_message() {
                self.handle_detail_tab_message(&msg.key, &msg.text, ctx);
            }
            return Ok(());
        }
        if view == CREATE_MR_TAB {
            if let Some(msg) = event.tab_message() {
                self.handle_create_mr_tab_message(&msg.key, &msg.text, ctx);
            }
            return Ok(());
        }
        if view == ACCOUNTS_TAB {
            if let Some(msg) = event.tab_message() {
                self.handle_accounts_tab_message(&msg.key, &msg.text, ctx);
            }
            return Ok(());
        }
        match event {
            ViewEvent::Button(id) => self.on_button(view, &id, ctx),
            ViewEvent::Select(key) => {
                self.note_selection(view, &key);
                Ok(())
            }
            ViewEvent::Expand(key) => {
                if view == PIPE_VIEW {
                    self.expand_pipeline(&key, ctx);
                }
                Ok(())
            }
            ViewEvent::Collapse(key) => {
                if view == PIPE_VIEW
                    && let Some(id) = key.strip_prefix("pipe:").and_then(|s| s.parse().ok())
                {
                    self.expanded_pipelines.remove(&id);
                    host::refresh_view(PIPE_VIEW);
                }
                Ok(())
            }
            ViewEvent::Activate(key) => self.on_activate(view, &key, ctx),
            _ => Ok(()),
        }
    }
}

impl Gitlab {
    fn load_filters(&mut self) {
        if let Ok(Some(v)) = host::storage::get(STORAGE_MR_STATE)
            && !v.is_empty()
        {
            self.mr_state = v;
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_MR_SCOPE)
            && !v.is_empty()
        {
            self.mr_scope = v;
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_ISSUE_STATE)
            && !v.is_empty()
        {
            self.issue_state = v;
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_ISSUE_SCOPE)
            && !v.is_empty()
        {
            self.issue_scope = v;
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_PIPE_BRANCH_ONLY) {
            self.pipe_branch_only = v == "true";
        }
    }

    fn on_button(&mut self, view: &str, id: &str, ctx: &Invocation) -> Result<(), Error> {
        match (view, id) {
            (_, "refresh") => {
                self.meta_cache.clear();
                if view == PIPE_VIEW {
                    self.pipeline_jobs.clear();
                }
                if view == MR_VIEW
                    && let Ok(keys) = host::storage::keys("mr-cache:")
                {
                    for k in keys {
                        let _ = host::storage::delete(&k);
                    }
                }
                host::refresh_view(view);
            }
            (_, "settings") => {
                let _ = host::open_settings(Some("#server"));
            }
            (_, "configure-server") => {
                self.configure_detected_server(ctx, None)?;
            }
            (MR_VIEW, "create") => {
                self.open_create_mr_form(ctx)?;
            }
            (MR_VIEW, "review") => {
                let iid = self.resolve_mr_iid(ctx, None)?;
                self.start_mr_review(ctx, iid)?;
            }
            (MR_VIEW, "checkout") => {
                let iid = self.resolve_mr_iid(ctx, None)?;
                self.checkout(ctx, iid)?;
            }
            (MR_VIEW, "approve") => {
                let iid = self.resolve_mr_iid(ctx, None)?;
                self.approve_mr(ctx, iid)?;
            }
            (MR_VIEW, "merge") => {
                let iid = self.resolve_mr_iid(ctx, None)?;
                self.merge_mr(ctx, iid)?;
            }
            (MR_VIEW, "filter") => {
                self.filter_merge_requests()?;
            }
            (PIPE_VIEW, "run") => {
                self.run_pipeline(ctx)?;
            }
            (PIPE_VIEW, "branch-filter") => {
                self.toggle_pipeline_branch_filter()?;
            }
            (ISSUE_VIEW, "create") => {
                self.create_issue(ctx)?;
            }
            (ISSUE_VIEW, "filter") => {
                self.filter_issues()?;
            }
            (TODO_VIEW, "done") => {
                self.mark_todo_done(ctx, None)?;
            }
            (TODO_VIEW, "done-all") => {
                self.mark_all_todos_done(ctx)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn note_selection(&mut self, view: &str, key: &str) {
        match view {
            MR_VIEW => {
                self.selected_mr = key.strip_prefix("mr:").and_then(|iid| iid.parse().ok());
            }
            ISSUE_VIEW => {
                self.selected_issue = key.strip_prefix("issue:").and_then(|iid| iid.parse().ok());
            }
            TODO_VIEW => {
                self.selected_todo = key.strip_prefix("todo:").and_then(|id| id.parse().ok());
            }
            PIPE_VIEW => {
                if let Some(id) = key.strip_prefix("pipe:").and_then(|s| s.parse().ok()) {
                    self.selected_pipeline = Some(id);
                    self.selected_job = None;
                } else if let Some(id) = key.strip_prefix("job:").and_then(|s| s.parse().ok()) {
                    self.selected_job = Some(id);
                }
            }
            _ => {}
        }
    }

    fn on_activate(&mut self, view: &str, key: &str, ctx: &Invocation) -> Result<(), Error> {
        match view {
            MR_VIEW => {
                if let Some(iid) = key.strip_prefix("mr:").and_then(|s| s.parse().ok()) {
                    self.selected_mr = Some(iid);
                    if self.open_mr_detail_tab(ctx, iid).is_err() {
                        self.open_view_link(view, key);
                    }
                }
            }
            ISSUE_VIEW => {
                if let Some(iid) = key.strip_prefix("issue:").and_then(|s| s.parse().ok()) {
                    self.selected_issue = Some(iid);
                    if self.open_issue_detail_tab(ctx, iid).is_err() {
                        self.open_view_link(view, key);
                    }
                }
            }
            PIPE_VIEW => {
                if let Some(job_id) = key.strip_prefix("job:").and_then(|s| s.parse().ok()) {
                    self.selected_job = Some(job_id);
                    self.open_job_log(ctx, job_id)?;
                } else {
                    self.open_view_link(view, key);
                }
            }
            TODO_VIEW => {
                if let Some(todo_id) = key.strip_prefix("todo:").and_then(|s| s.parse::<u64>().ok())
                {
                    self.selected_todo = Some(todo_id);
                    if let Some(todo) = self.todos_cache.iter().find(|t| t.id == todo_id).cloned() {
                        let same_proj = work(ctx).ok().is_some_and(|w| {
                            w.server
                                .remote
                                .project
                                .eq_ignore_ascii_case(&todo.project_path)
                        });
                        if same_proj && let Some(iid) = todo.target_iid {
                            let opened = match todo.target_type.as_str() {
                                "MergeRequest" => self.open_mr_detail_tab(ctx, iid).is_ok(),
                                "Issue" => self.open_issue_detail_tab(ctx, iid).is_ok(),
                                _ => false,
                            };
                            if opened {
                                return Ok(());
                            }
                        }
                        if !todo.target_url.is_empty() {
                            let _ = host::open_url(&todo.target_url);
                            return Ok(());
                        }
                    }
                }
                self.open_view_link(view, key);
            }
            _ => self.open_view_link(view, key),
        }
        Ok(())
    }

    fn open_view_link(&self, view: &str, key: &str) {
        if let Some(url) = self.view_links.get(view).and_then(|m| m.get(key)) {
            let _ = host::open_url(url);
        }
    }

    fn find_item_url(&self, key: &str) -> Option<String> {
        for map in self.view_links.values() {
            if let Some(url) = map.get(key) {
                return Some(url.clone());
            }
        }
        None
    }

    fn open_item_in_browser(&self, arg: Option<&str>) -> Result<Option<String>, Error> {
        let Some(key) = arg else {
            return Ok(None);
        };
        if let Some(url) = self.find_item_url(key) {
            host::open_url(&url)?;
        }
        Ok(None)
    }

    fn copy_item_link(&self, arg: Option<&str>) -> Result<Option<String>, Error> {
        let Some(key) = arg else {
            return Ok(None);
        };
        if let Some(url) = self.find_item_url(key) {
            host::copy_to_clipboard(&url).map_err(explain_and_guide)?;
            return Ok(Some(t("Copied link.", "已复制链接。").into()));
        }
        Ok(None)
    }

    fn get_meta(&mut self, work: &Work) -> Result<api::ProjectMeta, Error> {
        let cache_key = (
            work.server.remote.web.clone(),
            work.server.remote.project.clone(),
        );
        if let Some(meta) = self.meta_cache.get(&cache_key) {
            return Ok(meta.clone());
        }
        if !work.server.token_ready() {
            notify_missing_token();
            return Err(t(
                "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
            )
            .into());
        }
        let meta =
            api::project(&work.server, &work.server.remote.project).map_err(Error::from)?;
        self.meta_cache.insert(cache_key, meta.clone());
        Ok(meta)
    }

    fn render_merge_requests(&mut self, ctx: &Invocation) -> Result<View, Error> {
        let buttons = mr_buttons();
        let work = match require_work(ctx)? {
            Ok(work) => work,
            Err(message) => {
                let _ = host::set_view_badge(MR_VIEW, None);
                return Ok(self.unconfigured_or_message(ctx, &message, buttons));
            }
        };
        if !work.server.token_ready() {
            let _ = host::set_view_badge(MR_VIEW, None);
            return Ok(show(
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                ),
                with_settings_button(buttons),
                Some(&work.server.remote.project),
            ));
        }
        let meta = match self.get_meta(&work) {
            Ok(meta) => meta,
            Err(error) => {
                return Ok(show(
                    &error.to_string(),
                    buttons,
                    Some(&work.server.remote.project),
                ));
            }
        };
        let mrs = match load_merge_requests_incremental(
            &work.server,
            meta.id,
            &self.mr_state,
            &self.mr_scope,
        ) {
            Ok(mrs) => mrs,
            Err(error) => {
                return Ok(show(&error, buttons, Some(&work.server.remote.project)));
            }
        };
        let badge = if self.mr_state == "opened" && !mrs.is_empty() {
            Some(mrs.len().to_string())
        } else {
            None
        };
        let _ = host::set_view_badge(MR_VIEW, badge.as_deref());
        let status = format!(
            "{} · {} ({})",
            work.server.remote.project, self.mr_state, self.mr_scope
        );
        if mrs.is_empty() {
            self.view_links.remove(MR_VIEW);
            return Ok(show(
                t("No merge requests match this filter.", "没有符合条件的合并请求。"),
                buttons,
                Some(&status),
            ));
        }
        let mut items = Vec::new();
        let mut links = HashMap::new();
        for mr in mrs {
            let key = format!("mr:{}", mr.iid);
            let mut parts = mr.blocking_reasons();
            if let Some(ci) = &mr.pipeline_status
                && !parts.iter().any(|p| p.starts_with("CI"))
            {
                parts.push(format!("CI:{ci}"));
            }
            parts.push(format!("{} → {}", mr.source, mr.target));
            items.push(
                ListItem::new(&key, &format!("!{} {}", mr.iid, mr.title))
                    .icon("branch")
                    .detail(&parts.join(" · ")),
            );
            links.insert(key, mr.web_url);
        }
        self.view_links.insert(MR_VIEW.into(), links);
        Ok(with_buttons(View::new(Body::List(items)), buttons).status(&status))
    }

    fn render_pipelines(&mut self, ctx: &Invocation) -> Result<View, Error> {
        let buttons = pipeline_buttons(self.pipe_branch_only);
        let work = match require_work(ctx)? {
            Ok(work) => work,
            Err(message) => return Ok(self.unconfigured_or_message(ctx, &message, buttons)),
        };
        if !work.server.token_ready() {
            return Ok(show(
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                ),
                with_settings_button(buttons),
                Some(&work.server.remote.project),
            ));
        }
        let meta = match self.get_meta(&work) {
            Ok(meta) => meta,
            Err(error) => {
                return Ok(show(
                    &error.to_string(),
                    buttons,
                    Some(&work.server.remote.project),
                ));
            }
        };
        let branch_filter = if self.pipe_branch_only {
            work.branch.as_deref()
        } else {
            None
        };
        let pipelines = match api::pipelines(&work.server, meta.id, branch_filter) {
            Ok(pipelines) => pipelines,
            Err(error) => return Ok(show(&error, buttons, Some(&work.server.remote.project))),
        };
        let status = match branch_filter {
            Some(branch) => format!("{} · {branch}", work.server.remote.project),
            None => work.server.remote.project.clone(),
        };
        if pipelines.is_empty() {
            self.view_links.remove(PIPE_VIEW);
            return Ok(show(
                t("No pipelines.", "没有流水线。"),
                buttons,
                Some(&status),
            ));
        }
        let mut items = Vec::new();
        let mut links = HashMap::new();
        for pipeline in pipelines {
            let pkey = format!("pipe:{}", pipeline.id);
            let expanded = self.expanded_pipelines.contains(&pipeline.id);
            items.push(
                TreeItem::new(&pkey, &format!("#{} {}", pipeline.id, pipeline.status))
                    .icon(pipeline_icon(&pipeline.status))
                    .detail(&pipeline.git_ref)
                    .expandable(expanded),
            );
            links.insert(pkey.clone(), pipeline.web_url);
            if expanded
                && let Some(jobs) = self.pipeline_jobs.get(&pipeline.id) {
                    let mut by_stage: BTreeMap<&str, Vec<&api::Job>> = BTreeMap::new();
                    for job in jobs {
                        by_stage.entry(job.stage.as_str()).or_default().push(job);
                    }
                    for (stage, stage_jobs) in by_stage {
                        let skey = format!("stage:{}:{stage}", pipeline.id);
                        items.push(
                            TreeItem::new(&skey, stage)
                                .parent(&pkey)
                                .icon("folder")
                                .expandable(true),
                        );
                        for job in stage_jobs {
                            let jkey = format!("job:{}", job.id);
                            let detail = match job.duration {
                                Some(sec) => format!("{} · {sec}s", job.status),
                                None => job.status.clone(),
                            };
                            items.push(
                                TreeItem::new(&jkey, &job.name)
                                    .parent(&skey)
                                    .icon(pipeline_icon(&job.status))
                                    .detail(&detail),
                            );
                            links.insert(jkey, job.web_url.clone());
                        }
                    }
                }
        }
        self.view_links.insert(PIPE_VIEW.into(), links);
        Ok(with_buttons(View::new(Body::Tree(items)), buttons).status(&status))
    }

    fn expand_pipeline(&mut self, key: &str, ctx: &Invocation) {
        let Some(pipeline_id) = key.strip_prefix("pipe:").and_then(|s| s.parse::<u64>().ok()) else {
            return;
        };
        self.expanded_pipelines.insert(pipeline_id);
        if !self.pipeline_jobs.contains_key(&pipeline_id)
            && let Ok(work) = work(ctx)
                && let Ok(meta) = self.get_meta(&work)
                && let Ok(jobs) = api::pipeline_jobs(&work.server, meta.id, pipeline_id)
            {
                self.pipeline_jobs.insert(pipeline_id, jobs);
            }
        host::refresh_view(PIPE_VIEW);
    }

    fn render_issues(&mut self, ctx: &Invocation) -> Result<View, Error> {
        let buttons = issue_buttons();
        let work = match require_work(ctx)? {
            Ok(work) => work,
            Err(message) => return Ok(self.unconfigured_or_message(ctx, &message, buttons)),
        };
        if !work.server.token_ready() {
            return Ok(show(
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                ),
                with_settings_button(buttons),
                Some(&work.server.remote.project),
            ));
        }
        let meta = match self.get_meta(&work) {
            Ok(meta) => meta,
            Err(error) => {
                return Ok(show(
                    &error.to_string(),
                    buttons,
                    Some(&work.server.remote.project),
                ));
            }
        };
        let issues = match api::issues(
            &work.server,
            meta.id,
            &self.issue_state,
            Some(&self.issue_scope),
        ) {
            Ok(issues) => issues,
            Err(error) => return Ok(show(&error, buttons, Some(&work.server.remote.project))),
        };
        let status = format!(
            "{} · {} ({})",
            work.server.remote.project, self.issue_state, self.issue_scope
        );
        if issues.is_empty() {
            self.view_links.remove(ISSUE_VIEW);
            return Ok(show(
                t("No issues match this filter.", "没有符合条件的议题。"),
                buttons,
                Some(&status),
            ));
        }
        let mut items = Vec::new();
        let mut links = HashMap::new();
        for issue in issues {
            let key = format!("issue:{}", issue.iid);
            let detail = if !issue.labels.is_empty() {
                issue.labels.join(", ")
            } else {
                issue.author.clone()
            };
            let mut item =
                ListItem::new(&key, &format!("#{} {}", issue.iid, issue.title)).icon("problems");
            if !detail.is_empty() {
                item = item.detail(&detail);
            }
            items.push(item);
            links.insert(key, issue.web_url);
        }
        self.view_links.insert(ISSUE_VIEW.into(), links);
        Ok(with_buttons(View::new(Body::List(items)), buttons).status(&status))
    }

    fn answer_clone_page(&mut self, text: &str) {
        let request: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        if request.get("op").and_then(Value::as_str) == Some("set-protocol") {
            if let Some(proto) = request.get("protocol").and_then(Value::as_str)
                && (proto == "https" || proto == "ssh")
            {
                let _ = host::storage::set(STORAGE_CLONE_PROTOCOL, proto);
            }
            return;
        }
        let force = match request.get("op").and_then(Value::as_str) {
            Some("list") => false,
            Some("refresh") => true,
            _ => return,
        };
        let payload = match self.clone_payload(force) {
            Ok(payload) => payload,
            Err(error) => json!({
                "op": "error",
                "labels": clone_labels(),
                "message": error.to_string(),
                "hint": t("Check the server address and the network, then refresh.", "检查服务器地址和网络后再刷新。"),
            }),
        };
        let _ = host::post_view_message(CLONE_VIEW, &payload.to_string());
    }

    fn clone_payload(&mut self, force: bool) -> Result<Value, Error> {
        let servers = accounts::all_servers().map_err(Error::from)?;
        let ready_servers: Vec<_> = servers.into_iter().filter(|s| s.token_ready()).collect();
        if ready_servers.is_empty() {
            return Ok(json!({
                "op": "error",
                "labels": clone_labels(),
                "message": t("No GitLab personal access token yet.", "尚未配置 GitLab 个人访问令牌。"),
                "hint": t(
                    "Open Settings › Plugins › GitLab › Secrets, add a token with the api and read_user scopes, then refresh.",
                    "打开「设置 › 插件 › GitLab › Secrets」，填入具有 api 和 read_user 权限的令牌，然后刷新。",
                ),
            }));
        }
        if force || self.repos.is_none() {
            let mut all = Vec::new();
            let mut truncated = false;
            for server in &ready_servers {
                let (repos, trunc) = api::list_projects(server).map_err(Error::from)?;
                all.extend(repos);
                truncated |= trunc;
            }
            self.repos = Some(all);
            self.truncated = truncated;
        }
        let repos = self.repos.as_deref().unwrap_or(&[]);
        let listed: Vec<Value> = repos
            .iter()
            .map(|repo| {
                json!({
                    "name": repo.name,
                    "description": repo.description,
                    "private": repo.badge == "private",
                    "badge": if repo.badge.is_empty() { Value::Null } else { json!(repo.badge) },
                    "https": repo.https,
                    "ssh": if repo.ssh.is_empty() { Value::Null } else { json!(repo.ssh) },
                })
            })
            .collect();
        let protocol = host::storage::get(STORAGE_CLONE_PROTOCOL)
            .ok()
            .flatten()
            .filter(|p| p == "https" || p == "ssh")
            .unwrap_or_else(|| "https".into());
        Ok(json!({
            "op": "repos",
            "repos": listed,
            "labels": clone_labels(),
            "truncated": self.truncated,
            "protocol": protocol,
            "lang": host::locale(),
        }))
    }

    // ─── MR & Issue Rich Detail Web Tab (API 1.23 / 1.24) ────────────────────

    fn open_mr_detail_tab(&mut self, ctx: &Invocation, iid: u64) -> Result<(), Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let key = format!("mr:{}:{iid}", meta.id);
        let tab = WebTab {
            tab_id: DETAIL_TAB.into(),
            key: key.clone(),
            title: format!("MR !{iid}"),
            icon: Some("branch".into()),
            icon_data: None,
            params: Some(json!({ "kind": "mr", "projectId": meta.id, "iid": iid }).to_string()),
            badge: None,
            badge_tooltip: None,
            focus: true,
            placement: TabPlacement::Active,
        };
        self.detail_tabs
            .insert(key.clone(), (work.server.clone(), meta.id));
        host::open_web_tab(&tab)?;
        self.push_mr_detail(&key, &work.server, meta.id, iid)?;
        Ok(())
    }

    fn open_issue_detail_tab(&mut self, ctx: &Invocation, iid: u64) -> Result<(), Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let key = format!("issue:{}:{iid}", meta.id);
        let tab = WebTab {
            tab_id: DETAIL_TAB.into(),
            key: key.clone(),
            title: format!("Issue #{iid}"),
            icon: Some("problems".into()),
            icon_data: None,
            params: Some(json!({ "kind": "issue", "projectId": meta.id, "iid": iid }).to_string()),
            badge: None,
            badge_tooltip: None,
            focus: true,
            placement: TabPlacement::Active,
        };
        self.detail_tabs
            .insert(key.clone(), (work.server.clone(), meta.id));
        host::open_web_tab(&tab)?;
        self.push_issue_detail(&key, &work.server, meta.id, iid)?;
        Ok(())
    }

    fn push_mr_detail(
        &self,
        key: &str,
        server: &ResolvedServer,
        project_id: u64,
        iid: u64,
    ) -> Result<(), Error> {
        let mr = api::merge_request(server, project_id, iid).map_err(Error::from)?;
        let discussions = api::mr_discussions(server, project_id, iid).unwrap_or_default();
        let commits = api::mr_commits(server, project_id, iid).unwrap_or_default();
        let draft_notes = api::list_draft_notes(server, project_id, iid).unwrap_or_default();
        let approvals = api::mr_approvals(server, project_id, iid).ok();
        let unresolved_count = discussions
            .iter()
            .filter(|d| {
                d.notes.iter().any(|n| n.resolvable)
                    && d.notes.iter().filter(|n| n.resolvable).any(|n| !n.resolved)
            })
            .count();
        let (tone, badge_text) = if unresolved_count > 0 {
            (TabBadge::Warning, Some(unresolved_count.to_string()))
        } else {
            match mr.pipeline_status.as_deref() {
                Some("failed") => (TabBadge::Danger, None),
                Some("running") | Some("pending") => (TabBadge::Warning, None),
                Some("success") => (TabBadge::Success, None),
                _ => (TabBadge::None, None),
            }
        };
        let _ = host::set_web_tab_badge(
            DETAIL_TAB,
            key,
            tone,
            badge_text.as_deref(),
            mr.pipeline_status.as_deref(),
        );
        let threads: Vec<Value> = discussions
            .iter()
            .filter_map(|d| {
                let user_notes: Vec<Value> = d
                    .notes
                    .iter()
                    .filter(|n| !n.system)
                    .map(|n| {
                        json!({
                            "id": n.id,
                            "author": n.author,
                            "body": n.body,
                            "created_at": n.created_at,
                            "has_suggestion": api::extract_suggestion(&n.body).is_some(),
                        })
                    })
                    .collect();
                if user_notes.is_empty() {
                    return None;
                }
                let pos = d.notes.first().and_then(|n| n.position.as_ref());
                let path = pos.and_then(|p| p.new_path.as_deref().or(p.old_path.as_deref()));
                let (line, side) = match pos {
                    Some(p) if p.new_line.is_some() => (p.new_line, Some("right")),
                    Some(p) if p.old_line.is_some() => (p.old_line, Some("left")),
                    _ => (None, None),
                };
                let resolvable = d.notes.iter().any(|n| n.resolvable);
                let resolved =
                    resolvable && d.notes.iter().filter(|n| n.resolvable).all(|n| n.resolved);
                Some(json!({
                    "id": d.id,
                    "individual_note": d.individual_note,
                    "path": path,
                    "line": line,
                    "side": side,
                    "resolvable": resolvable,
                    "resolved": resolved,
                    "notes": user_notes,
                }))
            })
            .collect();
        let payload = json!({
            "op": "detail",
            "labels": detail_labels(),
            "data": {
                "kind": "mr",
                "iid": mr.iid,
                "title": mr.title,
                "description": mr.description,
                "state": mr.state,
                "draft": mr.draft,
                "has_conflicts": mr.has_conflicts,
                "pipeline_status": mr.pipeline_status,
                "author": mr.author,
                "source": mr.source,
                "target": mr.target,
                "labels": mr.labels,
                "assignees": mr.assignees,
                "reviewers": mr.reviewers,
                "web_url": mr.web_url,
                "approvals": approvals,
                "commits": commits,
                "pending_count": draft_notes.len(),
                "discussions": threads,
            }
        });
        let _ = host::post_tab_message(DETAIL_TAB, key, &payload.to_string());
        Ok(())
    }

    fn push_issue_detail(
        &self,
        key: &str,
        server: &ResolvedServer,
        project_id: u64,
        iid: u64,
    ) -> Result<(), Error> {
        let issue = api::issue(server, project_id, iid).map_err(Error::from)?;
        let notes = api::issue_notes(server, project_id, iid).unwrap_or_default();
        let threads: Vec<Value> = notes
            .into_iter()
            .filter(|n| !n.system)
            .map(|n| {
                json!({
                    "id": n.id.to_string(),
                    "individual_note": true,
                    "resolvable": false,
                    "resolved": false,
                    "notes": [{
                        "id": n.id,
                        "author": n.author,
                        "body": n.body,
                        "created_at": n.created_at,
                    }]
                })
            })
            .collect();
        let payload = json!({
            "op": "detail",
            "labels": detail_labels(),
            "data": {
                "kind": "issue",
                "iid": issue.iid,
                "title": issue.title,
                "description": issue.description,
                "state": issue.state,
                "author": issue.author,
                "labels": issue.labels,
                "assignees": issue.assignees,
                "web_url": issue.web_url,
                "discussions": threads,
            }
        });
        let _ = host::post_tab_message(DETAIL_TAB, key, &payload.to_string());
        Ok(())
    }

    fn handle_detail_tab_message(&mut self, key: &str, text: &str, ctx: &Invocation) {
        if let Err(err) = self.process_detail_tab_message(key, text, ctx) {
            let _ = host::post_tab_message(
                DETAIL_TAB,
                key,
                &json!({ "op": "error", "message": err.to_string() }).to_string(),
            );
        }
    }

    fn process_detail_tab_message(
        &mut self,
        key: &str,
        text: &str,
        ctx: &Invocation,
    ) -> Result<(), Error> {
        let req: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        let parsed = parse_detail_tab_key(key);
        let (server, project_id) = if let Some(cached) = self.detail_tabs.get(key).cloned() {
            cached
        } else {
            let work = work(ctx)?;
            let meta = self.get_meta(&work)?;
            (work.server, meta.id)
        };
        match (op, parsed) {
            ("load" | "refresh", Some(("mr", iid))) => {
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("load" | "refresh", Some(("issue", iid))) => {
                self.push_issue_detail(key, &server, project_id, iid)
            }
            ("open-url", _) => {
                if let Some(url) = req.get("url").and_then(Value::as_str) {
                    let _ = host::open_url(url);
                }
                Ok(())
            }
            ("review-changes", Some(("mr", iid))) => self.start_mr_review(ctx, iid),
            ("checkout", Some(("mr", iid))) => self.checkout(ctx, iid).map(|_| ()),
            ("checkout-worktree", Some(("mr", iid))) => {
                self.checkout_worktree(ctx, iid).map(|_| ())
            }
            ("react", Some(("mr", iid))) => {
                if let (Some(note_id), Some(emoji)) = (
                    req.get("noteId").and_then(Value::as_u64),
                    req.get("emoji").and_then(Value::as_str),
                ) {
                    api::add_mr_note_emoji(&server, project_id, iid, note_id, emoji)
                        .map_err(Error::from)?;
                    host::notify(
                        NotificationLevel::Info,
                        "GitLab",
                        &format!("Added :{emoji}: reaction."),
                    );
                }
                Ok(())
            }
            ("edit-note", Some(("mr", iid))) => {
                if let Some(note_id) = req.get("noteId").and_then(Value::as_u64) {
                    let current = req.get("body").and_then(Value::as_str);
                    if let Some(updated) =
                        host::input_multiline(t("Edit comment", "编辑评论"), current)?
                        && !updated.trim().is_empty()
                    {
                        api::update_mr_note(&server, project_id, iid, note_id, updated.trim())
                            .map_err(Error::from)?;
                        self.push_mr_detail(key, &server, project_id, iid)?;
                    }
                }
                Ok(())
            }
            ("delete-note", Some(("mr", iid))) => {
                if let Some(note_id) = req.get("noteId").and_then(Value::as_u64)
                    && host::confirm(t("Delete this comment?", "删除这条评论？"), "")?
                {
                    api::delete_mr_note(&server, project_id, iid, note_id)
                        .map_err(Error::from)?;
                    self.push_mr_detail(key, &server, project_id, iid)?;
                }
                Ok(())
            }
            ("apply-suggestion", Some(("mr", _iid))) => {
                let path = req.get("path").and_then(Value::as_str).unwrap_or("");
                let line = req.get("line").and_then(Value::as_u64).unwrap_or(1) as u32;
                let body = req.get("body").and_then(Value::as_str).unwrap_or("");
                self.apply_suggestion_locally(ctx, path, line, body)
            }
            ("draft-comment", Some(("mr", iid))) => {
                if let Some(body) = req.get("body").and_then(Value::as_str) {
                    api::create_draft_note(
                        &server,
                        project_id,
                        iid,
                        body,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .map_err(Error::from)?;
                }
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("submit-review", Some(("mr", iid))) => {
                api::publish_draft_notes(&server, project_id, iid).map_err(Error::from)?;
                host::notify(
                    NotificationLevel::Info,
                    "GitLab",
                    &format!("{} !{iid}", t("Submitted pending review for", "已提交批量审查评论")),
                );
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("discard-review", Some(("mr", iid))) => {
                if host::confirm(
                    t("Discard all pending review comments?", "丢弃所有待提交的审查评论？"),
                    &format!("!{iid}"),
                )? {
                    let drafts =
                        api::list_draft_notes(&server, project_id, iid).unwrap_or_default();
                    for d in drafts {
                        let _ = api::delete_draft_note(&server, project_id, iid, d.id);
                    }
                    self.push_mr_detail(key, &server, project_id, iid)?;
                }
                Ok(())
            }
            ("approve", Some(("mr", iid))) => {
                self.approve_mr(ctx, iid)?;
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("unapprove", Some(("mr", iid))) => {
                self.unapprove_mr(ctx, iid)?;
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("merge", Some(("mr", iid))) => {
                self.merge_mr(ctx, iid)?;
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("rebase", Some(("mr", iid))) => {
                self.rebase_mr(ctx, iid)?;
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("edit-metadata", Some(("mr", iid))) => {
                self.edit_mr_metadata(&server, project_id, iid)?;
                host::refresh_view(MR_VIEW);
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("edit-metadata", Some(("issue", iid))) => {
                self.edit_issue_metadata(&server, project_id, iid)?;
                host::refresh_view(ISSUE_VIEW);
                self.push_issue_detail(key, &server, project_id, iid)
            }
            ("resolve-conflicts", Some(("mr", iid))) => {
                let target = req.get("target").and_then(Value::as_str).unwrap_or("main");
                self.resolve_mr_conflicts_locally(ctx, iid, target)
            }
            ("toggle-draft", Some(("mr", iid))) => {
                let want_draft = req.get("draft").and_then(Value::as_bool).unwrap_or(false);
                let mr = api::merge_request(&server, project_id, iid).map_err(Error::from)?;
                let stripped = mr
                    .title
                    .strip_prefix("Draft: ")
                    .or_else(|| mr.title.strip_prefix("WIP: "))
                    .unwrap_or(&mr.title);
                let new_title = if want_draft {
                    format!("Draft: {stripped}")
                } else {
                    stripped.to_owned()
                };
                api::update_merge_request(&server, project_id, iid, Some(&new_title), None)
                    .map_err(Error::from)?;
                host::refresh_view(MR_VIEW);
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("set-state", Some(("mr", iid))) => {
                let ev = req.get("event").and_then(Value::as_str).unwrap_or("close");
                api::update_merge_request(&server, project_id, iid, None, Some(ev))
                    .map_err(Error::from)?;
                host::refresh_view(MR_VIEW);
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("set-state", Some(("issue", iid))) => {
                let ev = req.get("event").and_then(Value::as_str).unwrap_or("close");
                api::update_issue(&server, project_id, iid, ev).map_err(Error::from)?;
                host::refresh_view(ISSUE_VIEW);
                self.push_issue_detail(key, &server, project_id, iid)
            }
            ("comment", Some(("mr", iid))) => {
                if let Some(body) = req.get("body").and_then(Value::as_str) {
                    api::create_mr_note(&server, project_id, iid, body).map_err(Error::from)?;
                }
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("comment", Some(("issue", iid))) => {
                if let Some(body) = req.get("body").and_then(Value::as_str) {
                    api::create_issue_note(&server, project_id, iid, body)
                        .map_err(Error::from)?;
                }
                self.push_issue_detail(key, &server, project_id, iid)
            }
            ("reply", Some(("mr", iid))) => {
                if let (Some(disc), Some(body)) = (
                    req.get("discussionId").and_then(Value::as_str),
                    req.get("body").and_then(Value::as_str),
                ) {
                    api::reply_mr_discussion(&server, project_id, iid, disc, body)
                        .map_err(Error::from)?;
                }
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("resolve", Some(("mr", iid))) => {
                if let (Some(disc), Some(resolved)) = (
                    req.get("discussionId").and_then(Value::as_str),
                    req.get("resolved").and_then(Value::as_bool),
                ) {
                    api::resolve_mr_discussion(&server, project_id, iid, disc, resolved)
                        .map_err(Error::from)?;
                }
                self.push_mr_detail(key, &server, project_id, iid)
            }
            ("open-diff", Some(("mr", iid))) => {
                let path = req.get("path").and_then(Value::as_str).unwrap_or("");
                let line = req
                    .get("line")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .saturating_sub(1) as u32;
                let side = match req.get("side").and_then(Value::as_str) {
                    Some("left") => ReviewSide::Left,
                    _ => ReviewSide::Right,
                };
                self.open_mr_file_diff_at(ctx, iid, path, line, side)
            }
            _ => Ok(()),
        }
    }

    // ─── MR Inline Review & Change Review (API 1.24 / 1.25) ──────────────────

    fn start_mr_review(&mut self, ctx: &Invocation, iid: u64) -> Result<(), Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let mr = api::merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
        let (refs, changes) = api::mr_changes(&work.server, meta.id, iid).map_err(Error::from)?;
        let discussions = api::mr_discussions(&work.server, meta.id, iid).unwrap_or_default();
        let draft_notes = api::list_draft_notes(&work.server, meta.id, iid).unwrap_or_default();
        let first_path = changes.first().map(|c| c.display_path().to_owned());
        let mut active = ActiveMrReview {
            server: work.server,
            project_id: meta.id,
            mr_iid: iid,
            mr_title: mr.title,
            diff_refs: refs.or(mr.diff_refs),
            changes,
            discussions,
            draft_notes,
            pending_review: false,
            viewed_files: HashSet::new(),
            thread_cursor: None,
            file_cache: HashMap::new(),
        };
        active.load_viewed();
        if let Some(path) = first_path {
            let _ = review::open_change_in_review_diff(&mut active, &path, None);
        }
        review::set_active_review(active);
        host::refresh_view(MR_CHANGES_VIEW);
        let _ = host::reveal_view(MR_CHANGES_VIEW);
        Ok(())
    }

    fn open_mr_file_diff_at(
        &mut self,
        ctx: &Invocation,
        iid: u64,
        path: &str,
        line: u32,
        side: ReviewSide,
    ) -> Result<(), Error> {
        let mut active = match review::active_review_snapshot() {
            Some(a) if a.mr_iid == iid => a,
            _ => {
                let work = work(ctx)?;
                let meta = self.get_meta(&work)?;
                let mr = api::merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
                let (refs, changes) =
                    api::mr_changes(&work.server, meta.id, iid).map_err(Error::from)?;
                let discussions =
                    api::mr_discussions(&work.server, meta.id, iid).unwrap_or_default();
                let draft_notes =
                    api::list_draft_notes(&work.server, meta.id, iid).unwrap_or_default();
                let mut a = ActiveMrReview {
                    server: work.server,
                    project_id: meta.id,
                    mr_iid: iid,
                    mr_title: mr.title,
                    diff_refs: refs.or(mr.diff_refs),
                    changes,
                    discussions,
                    draft_notes,
                    pending_review: false,
                    viewed_files: HashSet::new(),
                    thread_cursor: None,
                    file_cache: HashMap::new(),
                };
                a.load_viewed();
                a
            }
        };
        review::open_change_in_review_diff(&mut active, path, Some((line, side)))?;
        review::set_active_review(active);
        Ok(())
    }

    fn compare_mr_revisions(&mut self, ctx: &Invocation, iid: u64) -> Result<(), Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let mr = api::merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
        let refs = mr.diff_refs.ok_or_else(|| {
            Error::from(t(
                "GitLab did not provide commit hashes for this merge request.",
                "GitLab 未返回该合并请求的提交哈希。",
            ))
        })?;
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let repo_root = project
            .vcs_status()
            .ok()
            .flatten()
            .map(|s| s.root)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| project.root().unwrap_or_default());
        host::open_revision_comparison(&RevisionComparison {
            repository: repo_root,
            left: refs.base_sha,
            right: refs.head_sha,
            left_label: Some(mr.target),
            right_label: Some(format!("!{iid} ({})", mr.source)),
        })
        .map_err(explain_and_guide)
    }

    // ─── Pipelines, Jobs, Logs, Polling (API 1.21 / 1.26) ────────────────────

    fn open_job_log(&mut self, ctx: &Invocation, job_id: u64) -> Result<(), Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let raw_trace = api::job_trace(&work.server, meta.id, job_id).map_err(Error::from)?;
        let trace = api::strip_ansi(&raw_trace);
        let (job_name, web_url, is_running) = self
            .pipeline_jobs
            .values()
            .flatten()
            .find(|j| j.id == job_id)
            .map(|j| {
                (
                    j.name.clone(),
                    j.web_url.clone(),
                    matches!(j.status.as_str(), "running" | "pending" | "created"),
                )
            })
            .unwrap_or_else(|| (format!("job-{job_id}"), String::new(), false));
        let key = format!("gitlab-job:{}:{job_id}", meta.id);
        let title = format!("CI: {job_name} (#{job_id})");
        let _ = host::output_clear(OUTPUT_CHANNEL);
        let _ = host::output_append(OUTPUT_CHANNEL, &format!("=== {title} ===\n{trace}\n"));
        self.job_logs.insert(
            key.clone(),
            JobLogContext {
                server: work.server,
                project_id: meta.id,
                job_id,
                web_url,
                last_len: trace.len(),
            },
        );
        if is_running {
            self.tailed_job_key = Some(key.clone());
            let _ = host::schedule(JOB_TAIL_TIMER_ID, 5_000);
        }
        host::open_content_tab(&ContentTab {
            key,
            title,
            file_name: Some(format!("{job_name}.log")),
            language: Some("plaintext".into()),
            content: trace,
            read_only: true,
            actions: vec![
                ContentAction {
                    id: "refresh".into(),
                    label: t("Refresh", "刷新").into(),
                    icon: Some("refresh".into()),
                    primary: false,
                    save: false,
                },
                ContentAction {
                    id: "retry".into(),
                    label: t("Retry", "重试").into(),
                    icon: Some("run".into()),
                    primary: false,
                    save: false,
                },
                ContentAction {
                    id: "cancel".into(),
                    label: t("Cancel", "取消").into(),
                    icon: Some("stop".into()),
                    primary: false,
                    save: false,
                },
                ContentAction {
                    id: "open".into(),
                    label: t("Open on GitLab", "在 GitLab 打开").into(),
                    icon: None,
                    primary: false,
                    save: false,
                },
            ],
        })?;
        Ok(())
    }

    fn handle_content_tab_action(&mut self, req: &ContentTabAction) {
        let Some(info) = self.job_logs.get(&req.key).cloned() else {
            return;
        };
        let reply = match req.action.as_str() {
            "refresh" => match api::job_trace(&info.server, info.project_id, info.job_id) {
                Ok(raw_trace) => {
                    let trace = api::strip_ansi(&raw_trace);
                    if let Some(entry) = self.job_logs.get_mut(&req.key) {
                        entry.last_len = trace.len();
                    }
                    ContentTabReply {
                        content: Some(trace),
                        status: Some(t("Refreshed.", "已刷新。").into()),
                        ..Default::default()
                    }
                }
                Err(err) => ContentTabReply {
                    error: Some(err),
                    ..Default::default()
                },
            },
            "retry" => match api::retry_job(&info.server, info.project_id, info.job_id) {
                Ok(job) => {
                    self.pipeline_jobs.clear();
                    host::refresh_view(PIPE_VIEW);
                    ContentTabReply {
                        status: Some(format!(
                            "{} #{}",
                            t("Retried job", "已重试任务"),
                            job.id
                        )),
                        ..Default::default()
                    }
                }
                Err(err) => ContentTabReply {
                    error: Some(err),
                    ..Default::default()
                },
            },
            "cancel" => match api::cancel_job(&info.server, info.project_id, info.job_id) {
                Ok(_) => {
                    self.pipeline_jobs.clear();
                    host::refresh_view(PIPE_VIEW);
                    ContentTabReply {
                        status: Some(t("Cancelled job.", "已取消任务。").into()),
                        ..Default::default()
                    }
                }
                Err(err) => ContentTabReply {
                    error: Some(err),
                    ..Default::default()
                },
            },
            "open" => {
                if !info.web_url.is_empty() {
                    let _ = host::open_url(&info.web_url);
                }
                ContentTabReply::default()
            }
            _ => ContentTabReply::default(),
        };
        let _ = host::reply_content_tab(&req.request_id, &reply);
    }

    fn retry_pipeline_or_job(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        if let Some(job_id) = arg
            .and_then(|s| s.strip_prefix("job:"))
            .and_then(|s| s.parse::<u64>().ok())
            .or(self.selected_job)
        {
            let job = api::retry_job(&work.server, meta.id, job_id).map_err(Error::from)?;
            self.pipeline_jobs.clear();
            host::refresh_view(PIPE_VIEW);
            host::notify(
                NotificationLevel::Info,
                "GitLab",
                &format!("{} {} (#{})", t("Retried job", "已重试任务"), job.name, job.id),
            );
            return Ok(None);
        }
        let Some(pid) = arg
            .and_then(|s| s.strip_prefix("pipe:"))
            .and_then(|s| s.parse::<u64>().ok())
            .or(self.selected_pipeline)
        else {
            return Err(t("Select a pipeline or job first.", "请先选择一个流水线或任务。").into());
        };
        let pipe = api::retry_pipeline(&work.server, meta.id, pid).map_err(Error::from)?;
        self.pipeline_jobs.remove(&pid);
        host::refresh_view(PIPE_VIEW);
        self.start_watching_pipeline(work.server, meta.id, pipe);
        Ok(None)
    }

    fn cancel_pipeline_or_job(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        if let Some(job_id) = arg
            .and_then(|s| s.strip_prefix("job:"))
            .and_then(|s| s.parse::<u64>().ok())
            .or(self.selected_job)
        {
            api::cancel_job(&work.server, meta.id, job_id).map_err(Error::from)?;
            self.pipeline_jobs.clear();
            host::refresh_view(PIPE_VIEW);
            return Ok(Some(t("Cancelled job.", "已取消任务。").into()));
        }
        let Some(pid) = arg
            .and_then(|s| s.strip_prefix("pipe:"))
            .and_then(|s| s.parse::<u64>().ok())
            .or(self.selected_pipeline)
        else {
            return Err(t("Select a pipeline or job first.", "请先选择一个流水线或任务。").into());
        };
        api::cancel_pipeline(&work.server, meta.id, pid).map_err(Error::from)?;
        self.pipeline_jobs.remove(&pid);
        host::refresh_view(PIPE_VIEW);
        Ok(Some(t("Cancelled pipeline.", "已取消流水线。").into()))
    }

    fn play_job(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let job_id = self.resolve_job_id(arg)?;
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let job = api::play_job(&work.server, meta.id, job_id).map_err(Error::from)?;
        self.pipeline_jobs.clear();
        host::refresh_view(PIPE_VIEW);
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} {}", t("Started manual job", "已触发手动任务"), job.name),
        );
        Ok(None)
    }

    fn run_pipeline(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let default_ref = work.branch.as_deref().unwrap_or(&meta.default_branch);
        let Some(git_ref) = host::input(
            t("Branch or tag for new pipeline", "运行流水线的分支或标签"),
            Some(default_ref),
        )?
        .filter(|s| plain(s)) else {
            return Ok(None);
        };
        let raw_vars = host::input_multiline(
            t(
                "Pipeline variables (optional, KEY=VALUE per line)",
                "流水线变量（可选，每行一个 KEY=VALUE）",
            ),
            None,
        )?
        .unwrap_or_default();
        let vars = api::parse_pipeline_vars(&raw_vars);
        let pipe = api::create_pipeline_with_vars(&work.server, meta.id, git_ref.trim(), &vars)
            .map_err(Error::from)?;
        host::refresh_view(PIPE_VIEW);
        self.start_watching_pipeline(work.server, meta.id, pipe);
        Ok(None)
    }

    fn poll_tailed_job(&mut self) {
        let Some(key) = self.tailed_job_key.clone() else {
            return;
        };
        let Some(info) = self.job_logs.get(&key).cloned() else {
            self.tailed_job_key = None;
            return;
        };
        if let Ok(raw) = api::job_trace(&info.server, info.project_id, info.job_id) {
            let clean = api::strip_ansi(&raw);
            if let Some(delta) = clean.get(info.last_len..)
                && !delta.is_empty()
            {
                let _ = host::output_append(OUTPUT_CHANNEL, delta);
                if let Some(entry) = self.job_logs.get_mut(&key) {
                    entry.last_len = clean.len();
                }
                let _ = host::schedule(JOB_TAIL_TIMER_ID, 5_000);
                return;
            }
        }
        self.tailed_job_key = None;
        host::cancel_schedule(JOB_TAIL_TIMER_ID);
    }

    fn run_pipeline_schedule(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let schedules = api::pipeline_schedules(&work.server, meta.id).map_err(Error::from)?;
        if schedules.is_empty() {
            return Ok(Some(
                t("No pipeline schedules found.", "没有配置定时流水线。").into(),
            ));
        }
        let items: Vec<_> = schedules
            .iter()
            .map(|s| {
                PickItem::new(&s.id.to_string(), &s.description)
                    .description(&format!("{} · {} ({})", s.git_ref, s.cron, if s.active { "active" } else { "inactive" }))
            })
            .collect();
        let Some(chosen) = host::pick(t("Run Pipeline Schedule", "触发定时流水线"), &items)? else {
            return Ok(None);
        };
        let Ok(sid) = chosen.parse::<u64>() else {
            return Ok(None);
        };
        api::play_pipeline_schedule(&work.server, meta.id, sid).map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab CI",
            &format!("{} #{sid}", t("Triggered pipeline schedule", "已触发定时流水线")),
        );
        host::refresh_view(PIPE_VIEW);
        Ok(None)
    }

    fn browse_packages(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let pkgs = api::packages(&work.server, meta.id).map_err(Error::from)?;
        if pkgs.is_empty() {
            return Ok(Some(t("No packages found.", "未找到软件包记录。").into()));
        }
        let items: Vec<_> = pkgs
            .iter()
            .map(|p| {
                PickItem::new(&p.id.to_string(), &format!("{} @ {}", p.name, p.version))
                    .description(&p.package_type)
            })
            .collect();
        let Some(chosen) = host::pick(t("GitLab Package Registry", "GitLab 软件包仓库"), &items)?
        else {
            return Ok(None);
        };
        if let Some(pkg) = pkgs.into_iter().find(|p| p.id.to_string() == chosen) {
            let coord = format!("{}:{}", pkg.name, pkg.version);
            let _ = host::copy_to_clipboard(&coord);
            return Ok(Some(format!(
                "{} {coord}",
                t("Copied package coordinate:", "已复制包版本：")
            )));
        }
        Ok(None)
    }

    fn browse_registry(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let repos = api::registry_repositories(&work.server, meta.id).map_err(Error::from)?;
        if repos.is_empty() {
            return Ok(Some(
                t("No container repositories found.", "未找到容器镜像仓库。").into(),
            ));
        }
        let items: Vec<_> = repos
            .iter()
            .map(|r| PickItem::new(&r.id.to_string(), &r.path).description(&r.location))
            .collect();
        let Some(chosen) =
            host::pick(t("GitLab Container Registry", "GitLab 容器镜像仓库"), &items)?
        else {
            return Ok(None);
        };
        if let Some(repo) = repos.into_iter().find(|r| r.id.to_string() == chosen) {
            let loc = if repo.location.is_empty() {
                repo.path
            } else {
                repo.location
            };
            let _ = host::copy_to_clipboard(&loc);
            return Ok(Some(format!(
                "{} {loc}",
                t("Copied image location:", "已复制镜像地址：")
            )));
        }
        Ok(None)
    }

    // ─── One-Page New MR Web Tab + Metadata Edit + Conflict Helper ───────────

    fn open_create_mr_form(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let key = format!("create-mr:{}", meta.id);
        let tab = WebTab {
            tab_id: CREATE_MR_TAB.into(),
            key: key.clone(),
            title: t("New Merge Request", "新建合并请求").into(),
            icon: Some("add".into()),
            icon_data: None,
            params: Some(json!({ "projectId": meta.id }).to_string()),
            badge: None,
            badge_tooltip: None,
            focus: true,
            placement: TabPlacement::Active,
        };
        host::open_web_tab(&tab)?;
        self.push_create_mr_init(&key, &work, &meta, ctx);
        Ok(None)
    }

    fn push_create_mr_init(
        &self,
        key: &str,
        work: &Work,
        meta: &api::ProjectMeta,
        ctx: &Invocation,
    ) {
        let mut branches = api::branches(&work.server, meta.id).unwrap_or_default();
        if !meta.default_branch.is_empty() && !branches.contains(&meta.default_branch) {
            branches.insert(0, meta.default_branch.clone());
        }
        let (mut members, _) =
            api::search_members(&work.server, meta.id, "", 1).unwrap_or_default();
        let (labels, _) = api::search_labels(&work.server, meta.id, "", 1).unwrap_or_default();
        let mut templates = Vec::new();
        let mut suggested_title = String::new();
        let mut needs_push = false;
        if let Some(project) = ctx.project() {
            let codeowners_content = [".gitlab/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"]
                .iter()
                .find_map(|p| project.read_file(p).ok());
            if let Some(co) = codeowners_content {
                let mut changed_paths = Vec::new();
                if git::safe_ref(&meta.default_branch)
                    && let Ok(out) = project.run_process(
                        "git",
                        &[
                            "diff".into(),
                            "--name-only".into(),
                            format!("{}...HEAD", meta.default_branch),
                        ],
                        None,
                    )
                    && out.status == Some(0)
                {
                    changed_paths.extend(
                        out.stdout
                            .lines()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                    );
                }
                if changed_paths.is_empty()
                    && let Some(ref f) = work.file
                {
                    changed_paths.push(f.relative.clone());
                }
                let codeowner_usernames = editor_extras::parse_codeowners(&co, &changed_paths);
                if !codeowner_usernames.is_empty() {
                    for m in &mut members {
                        if codeowner_usernames
                            .iter()
                            .any(|u| u.eq_ignore_ascii_case(&m.username))
                        {
                            m.name = format!("{} (CODEOWNER)", m.name);
                        }
                    }
                    members.sort_by_key(|m| !m.name.ends_with("(CODEOWNER)"));
                }
            }
            if let Ok(paths) = project.find_files(".gitlab/merge_request_templates/*.md", 30) {
                for p in paths {
                    if let Ok(content) = project.read_file(&p) {
                        let name = p.rsplit(['/', '\\']).next().unwrap_or(&p).to_owned();
                        templates.push(json!({ "name": name, "content": content }));
                    }
                }
            }
            if let Ok(mut logs) = project.vcs_log(None, 1)
                && let Some(c) = logs.pop()
            {
                suggested_title = c.subject;
            }
            if let Ok(Some(status)) = project.vcs_status() {
                needs_push = status.upstream.is_none() || status.ahead > 0;
            }
        }
        let payload = json!({
            "op": "init",
            "project": work.server.remote.project,
            "source": work.branch.as_deref().unwrap_or(""),
            "target": meta.default_branch,
            "branches": branches,
            "templates": templates,
            "members": members,
            "labels": labels,
            "title": suggested_title,
            "needsPush": needs_push,
            "i18n": {
                "heading": t("New Merge Request", "新建合并请求"),
                "source": t("Source branch", "源分支"),
                "target": t("Target branch", "目标分支"),
                "title": t("Title", "标题"),
                "titlePlaceholder": t("Merge request title", "合并请求标题"),
                "template": t("Template", "模板"),
                "noTemplate": t("(Choose template…)", "（选择模板…）"),
                "description": t("Description", "描述"),
                "reviewers": t("Reviewers", "审查人"),
                "assignees": t("Assignees", "指派人"),
                "labels": t("Labels", "标签"),
                "draft": t("Mark as Draft", "标记为草稿 (Draft)"),
                "deleteBranch": t("Delete source branch when merged", "合并后删除源分支"),
                "squash": t("Squash commits", "合并时压缩提交 (Squash)"),
                "pushFirst": t("Push local branch first", "先推送本地分支到远端"),
                "submit": t("Create Merge Request", "创建合并请求"),
                "creating": t("Creating…", "正在创建…"),
            }
        });
        let _ = host::post_tab_message(CREATE_MR_TAB, key, &payload.to_string());
    }

    fn handle_create_mr_tab_message(&mut self, key: &str, text: &str, ctx: &Invocation) {
        let req: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        let Ok(work) = work(ctx) else {
            let _ = host::post_tab_message(
                CREATE_MR_TAB,
                key,
                &json!({ "op": "error", "message": "No GitLab repository found." }).to_string(),
            );
            return;
        };
        let Ok(meta) = self.get_meta(&work) else {
            return;
        };
        match op {
            "load" => self.push_create_mr_init(key, &work, &meta, ctx),
            "submit" => {
                let source = req.get("source").and_then(Value::as_str).unwrap_or("").trim();
                let target = req.get("target").and_then(Value::as_str).unwrap_or("").trim();
                let title = req.get("title").and_then(Value::as_str).unwrap_or("").trim();
                let description = req.get("description").and_then(Value::as_str).unwrap_or("");
                let draft = req.get("draft").and_then(Value::as_bool).unwrap_or(false);
                let remove_source_branch = req
                    .get("removeSourceBranch")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let squash = req.get("squash").and_then(Value::as_bool).unwrap_or(false);
                let push_first = req
                    .get("pushFirst")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let reviewer_ids: Vec<u64> = req
                    .get("reviewerIds")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                let assignee_ids: Vec<u64> = req
                    .get("assigneeIds")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                let labels: Vec<String> = req
                    .get("labels")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();

                if !plain(source) || !plain(target) || !plain(title) {
                    let _ = host::post_tab_message(
                        CREATE_MR_TAB,
                        key,
                        &json!({ "op": "error", "message": "Source branch, target branch, and title are required." }).to_string(),
                    );
                    return;
                }
                if source == target {
                    let _ = host::post_tab_message(
                        CREATE_MR_TAB,
                        key,
                        &json!({ "op": "error", "message": "Source and target branches must be different." }).to_string(),
                    );
                    return;
                }
                if push_first {
                    if !git::safe_ref(source) {
                        let _ = host::post_tab_message(
                            CREATE_MR_TAB,
                            key,
                            &json!({ "op": "error", "message": "Source branch name is not a valid git ref." }).to_string(),
                        );
                        return;
                    }
                    if let Err(err) = git(
                        ctx,
                        &[
                            "push".into(),
                            "-u".into(),
                            work.remote.clone(),
                            format!("HEAD:refs/heads/{source}"),
                        ],
                    ) {
                        let _ = host::post_tab_message(
                            CREATE_MR_TAB,
                            key,
                            &json!({ "op": "error", "message": err.to_string() }).to_string(),
                        );
                        return;
                    }
                }
                match api::create_merge_request(
                    &work.server,
                    meta.id,
                    &api::CreateMrOptions {
                        source,
                        target,
                        title,
                        description,
                        draft,
                        remove_source_branch,
                        squash,
                        assignee_ids,
                        reviewer_ids,
                        labels,
                    },
                ) {
                    Ok(mr) => {
                        let _ = host::close_web_tab(CREATE_MR_TAB, key);
                        host::notify(
                            NotificationLevel::Info,
                            "GitLab",
                            &format!("{} !{}", t("Created", "已创建"), mr.iid),
                        );
                        host::refresh_view(MR_VIEW);
                        self.refresh_status(ctx);
                        let _ = self.open_mr_detail_tab(ctx, mr.iid);
                    }
                    Err(err) => {
                        let _ = host::post_tab_message(
                            CREATE_MR_TAB,
                            key,
                            &json!({ "op": "error", "message": err }).to_string(),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn edit_mr_metadata(
        &self,
        server: &ResolvedServer,
        project_id: u64,
        iid: u64,
    ) -> Result<(), Error> {
        let Some(fields) = host::pick_many(
            t("Edit MR metadata", "编辑合并请求元数据"),
            &[
                PickItem::new("reviewers", t("Reviewers", "审查人")),
                PickItem::new("assignees", t("Assignees", "指派人")),
                PickItem::new("labels", t("Labels", "标签")),
                PickItem::new("milestone", t("Milestone", "里程碑")),
            ],
        )? else {
            return Ok(());
        };
        if fields.is_empty() {
            return Ok(());
        }
        let reviewers = if fields.iter().any(|f| f == "reviewers") {
            Some(pick_users_search(
                server,
                project_id,
                t("Select reviewers", "选择审查人"),
            )?)
        } else {
            None
        };
        let assignees = if fields.iter().any(|f| f == "assignees") {
            Some(pick_users_search(
                server,
                project_id,
                t("Select assignees", "选择指派人"),
            )?)
        } else {
            None
        };
        let labels = if fields.iter().any(|f| f == "labels") {
            Some(pick_labels_search(server, project_id)?)
        } else {
            None
        };
        let milestone_id = if fields.iter().any(|f| f == "milestone") {
            let ms = api::milestones(server, project_id).unwrap_or_default();
            let items: Vec<_> = ms
                .iter()
                .map(|m| PickItem::new(&m.id.to_string(), &m.title))
                .collect();
            host::pick(t("Milestone", "里程碑"), &items)?.and_then(|s| s.parse().ok())
        } else {
            None
        };
        api::update_mr_metadata(
            server,
            project_id,
            iid,
            assignees.as_deref(),
            reviewers.as_deref(),
            labels.as_deref(),
            milestone_id,
        )
        .map_err(Error::from)?;
        Ok(())
    }

    fn edit_issue_metadata(
        &self,
        server: &ResolvedServer,
        project_id: u64,
        iid: u64,
    ) -> Result<(), Error> {
        let Some(fields) = host::pick_many(
            t("Edit Issue metadata", "编辑议题元数据"),
            &[
                PickItem::new("assignees", t("Assignees", "指派人")),
                PickItem::new("labels", t("Labels", "标签")),
                PickItem::new("milestone", t("Milestone", "里程碑")),
            ],
        )? else {
            return Ok(());
        };
        if fields.is_empty() {
            return Ok(());
        }
        let assignees = if fields.iter().any(|f| f == "assignees") {
            Some(pick_users_search(
                server,
                project_id,
                t("Select assignees", "选择指派人"),
            )?)
        } else {
            None
        };
        let labels = if fields.iter().any(|f| f == "labels") {
            Some(pick_labels_search(server, project_id)?)
        } else {
            None
        };
        let milestone_id = if fields.iter().any(|f| f == "milestone") {
            let ms = api::milestones(server, project_id).unwrap_or_default();
            let items: Vec<_> = ms
                .iter()
                .map(|m| PickItem::new(&m.id.to_string(), &m.title))
                .collect();
            host::pick(t("Milestone", "里程碑"), &items)?.and_then(|s| s.parse().ok())
        } else {
            None
        };
        api::update_issue_metadata(
            server,
            project_id,
            iid,
            assignees.as_deref(),
            labels.as_deref(),
            milestone_id,
        )
        .map_err(Error::from)?;
        Ok(())
    }

    fn resolve_mr_conflicts_locally(
        &mut self,
        ctx: &Invocation,
        iid: u64,
        target_branch: &str,
    ) -> Result<(), Error> {
        if !git::safe_ref(target_branch) {
            return Err(Error::from("Unsafe target branch name."));
        }
        if !host::confirm(
            t(
                "Check out MR branch and merge target branch locally to resolve conflicts?",
                "检出 MR 分支并在本地合并目标分支以解决冲突？",
            ),
            &format!("mr-{iid} ← {target_branch}"),
        )? {
            return Ok(());
        }
        let work = work(ctx)?;
        self.checkout(ctx, iid)?;
        git(
            ctx,
            &[
                "fetch".into(),
                work.remote.clone(),
                target_branch.to_owned(),
            ],
        )?;
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let merge_ref = format!("{}/{target_branch}", work.remote);
        let out = project
            .run_process("git", &["merge".into(), merge_ref], None)
            .map_err(explain_and_guide)?;
        if out.status == Some(0) {
            host::notify(
                NotificationLevel::Info,
                "GitLab",
                t("Merged cleanly without conflicts.", "已干净合并，无冲突。"),
            );
        } else {
            host::notify(
                NotificationLevel::Warning,
                "GitLab",
                t(
                    "Merge paused with conflicts. Resolve them in the Commit / Conflicts panel, then commit and push.",
                    "合并产生冲突，请在 Commit / 冲突面板中解决冲突后提交并推送。",
                ),
            );
        }
        Ok(())
    }

    fn watch_pipeline(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let Some(pid) = arg
            .and_then(|s| s.strip_prefix("pipe:"))
            .and_then(|s| s.parse::<u64>().ok())
            .or(self.selected_pipeline)
        else {
            return Err(t("Select a pipeline first.", "请先选择一个流水线。").into());
        };
        let pipes = api::pipelines(&work.server, meta.id, None).map_err(Error::from)?;
        let pipe = pipes
            .into_iter()
            .find(|p| p.id == pid)
            .ok_or_else(|| Error::NotFound(format!("pipeline #{pid}")))?;
        self.start_watching_pipeline(work.server, meta.id, pipe);
        Ok(None)
    }

    fn start_watching_pipeline(
        &mut self,
        server: ResolvedServer,
        project_id: u64,
        pipe: api::Pipeline,
    ) {
        let title = format!("GitLab Pipeline #{} ({})", pipe.id, pipe.git_ref);
        self.poll_task = host::begin_detached_task(POLL_TASK_ID, &title).ok();
        if let Some(task) = &self.poll_task {
            task.report(0, None, Some(&pipe.status));
        }
        self.watched_pipeline = Some(WatchedPipeline {
            server,
            project_id,
            pipeline_id: pipe.id,
            git_ref: pipe.git_ref,
            web_url: pipe.web_url,
        });
        let _ = host::schedule(POLL_TIMER_ID, 10_000);
    }

    fn stop_watching_pipeline(&mut self) {
        self.watched_pipeline = None;
        self.poll_task = None;
        host::cancel_schedule(POLL_TIMER_ID);
    }

    fn poll_watched_pipeline(&mut self, _ctx: &Invocation) {
        let Some(watched) = self.watched_pipeline.clone() else {
            return;
        };
        if self.poll_task.as_ref().is_some_and(|t| t.is_cancelled()) {
            self.stop_watching_pipeline();
            return;
        }
        let Ok(pipes) = api::pipelines(&watched.server, watched.project_id, Some(&watched.git_ref))
        else {
            let _ = host::schedule(POLL_TIMER_ID, 15_000);
            return;
        };
        let Some(current) = pipes.into_iter().find(|p| p.id == watched.pipeline_id) else {
            self.stop_watching_pipeline();
            return;
        };
        self.pipeline_jobs.remove(&watched.pipeline_id);
        host::refresh_view(PIPE_VIEW);
        if matches!(
            current.status.as_str(),
            "created" | "waiting_for_resource" | "preparing" | "pending" | "running"
        ) {
            if let Some(task) = &self.poll_task {
                task.report(0, None, Some(&current.status));
            }
            let _ = host::schedule(POLL_TIMER_ID, 10_000);
            return;
        }
        let level = match current.status.as_str() {
            "success" => NotificationLevel::Info,
            "failed" => NotificationLevel::Error,
            _ => NotificationLevel::Warning,
        };
        let body = format!(
            "Pipeline #{} ({}) {}",
            current.id, current.git_ref, current.status
        );
        let actions = vec![
            NotificationAction::new(t("Show Pipelines", "查看流水线"), "show-pipelines"),
            NotificationAction::new(t("Retry", "重试"), "retry-pipeline-or-job")
                .argument(format!("pipe:{}", current.id)),
        ];
        if host::notify_with_actions(level, "GitLab CI", &body, &actions).is_err() {
            host::notify(level, "GitLab CI", &body);
        }
        let _ = watched.web_url;
        self.stop_watching_pipeline();
    }

    fn toggle_pipeline_branch_filter(&mut self) -> Result<Option<String>, Error> {
        self.pipe_branch_only = !self.pipe_branch_only;
        let _ = host::storage::set(
            STORAGE_PIPE_BRANCH_ONLY,
            if self.pipe_branch_only { "true" } else { "false" },
        );
        host::refresh_view(PIPE_VIEW);
        Ok(None)
    }

    // ─── Filters (MR / Issue) ────────────────────────────────────────────────

    fn filter_merge_requests(&mut self) -> Result<Option<String>, Error> {
        let Some(state) = host::pick(
            t("Merge request state", "合并请求状态"),
            &[
                PickItem::new("opened", t("Opened", "打开中")),
                PickItem::new("merged", t("Merged", "已合并")),
                PickItem::new("closed", t("Closed", "已关闭")),
                PickItem::new("all", t("All", "全部")),
            ],
        )? else {
            return Ok(None);
        };
        let Some(scope) = host::pick(
            t("Merge request scope", "合并请求范围"),
            &[
                PickItem::new("all", t("All", "全部")),
                PickItem::new("assigned_to_me", t("Assigned to me", "指派给我")),
                PickItem::new("created_by_me", t("Created by me", "由我创建")),
            ],
        )? else {
            return Ok(None);
        };
        self.mr_state = state;
        self.mr_scope = scope;
        let _ = host::storage::set(STORAGE_MR_STATE, &self.mr_state);
        let _ = host::storage::set(STORAGE_MR_SCOPE, &self.mr_scope);
        host::refresh_view(MR_VIEW);
        Ok(None)
    }

    fn filter_issues(&mut self) -> Result<Option<String>, Error> {
        let Some(state) = host::pick(
            t("Issue state", "议题状态"),
            &[
                PickItem::new("opened", t("Opened", "打开中")),
                PickItem::new("closed", t("Closed", "已关闭")),
                PickItem::new("all", t("All", "全部")),
            ],
        )? else {
            return Ok(None);
        };
        let Some(scope) = host::pick(
            t("Issue scope", "议题范围"),
            &[
                PickItem::new("all", t("All", "全部")),
                PickItem::new("assigned_to_me", t("Assigned to me", "指派给我")),
                PickItem::new("created_by_me", t("Created by me", "由我创建")),
            ],
        )? else {
            return Ok(None);
        };
        self.issue_state = state;
        self.issue_scope = scope;
        let _ = host::storage::set(STORAGE_ISSUE_STATE, &self.issue_state);
        let _ = host::storage::set(STORAGE_ISSUE_SCOPE, &self.issue_scope);
        host::refresh_view(ISSUE_VIEW);
        Ok(None)
    }

    // ─── Git Log & Branch Menu Actions (API 1.21 / 1.26) ─────────────────────

    fn commit_action(&mut self, ctx: &Invocation, copy: bool) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let commits = ctx.git_action_commits();
        let hash = commits
            .first()
            .map(|c| c.hash.clone())
            .or_else(|| work.commit.clone())
            .ok_or_else(|| {
                Error::from(t(
                    "Select a Git commit first.",
                    "请先选择一个 Git 提交。",
                ))
            })?;
        let url = git::commit_url(&work.server.remote.web, &work.server.remote.project, &hash);
        if copy {
            host::copy_to_clipboard(&url).map_err(explain_and_guide)?;
            Ok(Some(t("Copied commit link.", "已复制提交链接。").into()))
        } else {
            host::open_url(&url).map_err(explain_and_guide)?;
            Ok(None)
        }
    }

    fn show_commit_mrs(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let commits = ctx.git_action_commits();
        let hash = commits
            .first()
            .map(|c| c.hash.clone())
            .or_else(|| work.commit.clone())
            .ok_or_else(|| {
                Error::from(t("Select a Git commit first.", "请先选择一个 Git 提交。"))
            })?;
        let meta = self.get_meta(&work)?;
        let mrs = api::commit_merge_requests(&work.server, meta.id, &hash).map_err(Error::from)?;
        if mrs.is_empty() {
            return Ok(Some(
                t(
                    "No merge request is associated with this commit.",
                    "该提交没有关联的合并请求。",
                )
                .into(),
            ));
        }
        if mrs.len() == 1 {
            self.open_mr_detail_tab(ctx, mrs[0].iid)?;
            return Ok(None);
        }
        let items: Vec<_> = mrs
            .iter()
            .map(|mr| {
                PickItem::new(&mr.iid.to_string(), &format!("!{} {}", mr.iid, mr.title))
                    .description(&format!("{} → {}", mr.source, mr.target))
            })
            .collect();
        if let Some(chosen) = host::pick(t("Associated merge requests", "关联的合并请求"), &items)?
            && let Ok(iid) = chosen.parse::<u64>()
        {
            self.open_mr_detail_tab(ctx, iid)?;
        }
        Ok(None)
    }

    fn create_mr_for_branch(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let branch = ctx
            .git_action_context()
            .and_then(|g| g.branch)
            .map(|b| b.name);
        self.create_merge_request(ctx, branch)
    }

    fn open_branch_on_gitlab(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let branch = ctx
            .git_action_context()
            .and_then(|g| g.branch)
            .map(|b| b.name)
            .or(work.branch)
            .ok_or_else(|| {
                Error::from(t("No Git branch is selected.", "未选择 Git 分支。"))
            })?;
        let url = git::branch_url(&work.server.remote.web, &work.server.remote.project, &branch);
        host::open_url(&url).map_err(explain_and_guide)?;
        Ok(None)
    }

    // ─── Multi-Instance Accounts (API 1.26 secretGroups) ─────────────────────

    fn bind_legacy_token(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        if !host::secret_is_set("token") {
            let msg = t(
                "No legacy token is set in Settings › Plugins › GitLab › Secrets.",
                "「设置 › 插件 › GitLab › Secrets」中未设置旧版令牌。",
            );
            host::notify(NotificationLevel::Warning, "GitLab", msg);
            return Ok(Some(msg.into()));
        }
        let suggested = git::server_from_setting(host::setting_string("server").as_deref())
            .map(|r| r.web)
            .unwrap_or_else(|_| "https://gitlab.com".into());
        let Some(raw) = host::input(
            t(
                "Enter the exact GitLab server URL that your saved Settings token belongs to",
                "输入设置中已保存的旧版令牌所属的精确 GitLab 服务器地址",
            ),
            Some(&suggested),
        )?
        .filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        let parsed = git::server_from_setting(Some(raw.trim())).map_err(Error::from)?;
        if !host::confirm(
            &format!(
                "{} {}?",
                t(
                    "Bind the saved legacy Settings token exclusively to",
                    "确认将设置中保存的旧版令牌仅绑定到",
                ),
                parsed.web
            ),
            t(
                "It will only be sent to this exact scheme, host, and port.",
                "该令牌将仅发送到此精确协议、主机和端口。",
            ),
        )? {
            return Ok(None);
        }
        let bound = accounts::bind_legacy_token_origin(&parsed.web).map_err(Error::from)?;
        self.repos = None;
        self.meta_cache.clear();
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!(
                "{} {bound}",
                t("Bound legacy token to", "已将旧版令牌绑定到")
            ),
        );
        host::refresh_view(MR_VIEW);
        host::refresh_view(PIPE_VIEW);
        host::refresh_view(ISSUE_VIEW);
        host::refresh_view(TODO_VIEW);
        self.refresh_status(ctx);
        Ok(Some(bound))
    }

    fn manage_accounts(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let tab = WebTab {
            tab_id: ACCOUNTS_TAB.into(),
            key: ACCOUNTS_TAB_KEY.into(),
            title: t("GitLab Accounts & Servers", "GitLab 账号与服务器").into(),
            icon: Some("settings".into()),
            icon_data: None,
            params: None,
            badge: None,
            badge_tooltip: None,
            focus: true,
            placement: TabPlacement::Active,
        };
        host::open_web_tab(&tab)?;
        self.push_accounts_state(ACCOUNTS_TAB_KEY, ctx, None, None, &HashMap::new());
        Ok(None)
    }

    fn push_accounts_state(
        &self,
        key: &str,
        ctx: &Invocation,
        feedback: Option<&str>,
        feedback_kind: Option<&str>,
        test_results: &HashMap<String, (bool, String)>,
    ) {
        let saved = accounts::load_accounts();
        let servers = accounts::all_servers().unwrap_or_default();
        let unbound_legacy = accounts::has_unbound_legacy_token();
        let default_origin = git::server_from_setting(host::setting_string("server").as_deref())
            .map(|r| r.web)
            .unwrap_or_else(|_| "https://gitlab.com".into());

        let server_rows: Vec<Value> = servers
            .iter()
            .map(|srv| {
                let saved_acc = saved.iter().find(|a| git::same_origin(&a.web, &srv.remote.web));
                let is_default = git::same_origin(&srv.remote.web, &default_origin);
                let source = if saved_acc.is_some() {
                    t("Keychain Account", "钥匙串账号")
                } else if is_default {
                    t("Primary Setting", "主服务器设置")
                } else {
                    t("Settings Instance", "设置实例")
                };
                let needs_confirm = saved_acc.is_none() && is_default && unbound_legacy;
                let (test_ok, test_result) = match test_results.get(&srv.remote.web) {
                    Some((ok, msg)) => (Some(*ok), Some(msg.as_str())),
                    None => (None, None),
                };
                json!({
                    "accountId": saved_acc.map(|a| a.id.as_str()),
                    "label": srv.label,
                    "host": srv.remote.host,
                    "web": srv.remote.web,
                    "source": source,
                    "tokenReady": srv.token_ready(),
                    "needsConfirm": needs_confirm,
                    "testOk": test_ok,
                    "testResult": test_result,
                })
            })
            .collect();

        let remotes = self.collect_all_open_project_remotes(ctx);
        let detected: Vec<Value> = accounts::candidate_project_remotes(&remotes)
            .into_iter()
            .filter(|(_, p, is_ssh)| {
                !servers.iter().any(|s| {
                    s.token_ready()
                        && if *is_ssh {
                            git::same_host(&s.remote.host, &p.host)
                        } else {
                            git::same_origin(&s.remote.web, &p.web)
                        }
                })
            })
            .map(|(rname, p, _)| {
                json!({
                    "remote": rname,
                    "host": p.host,
                    "web": p.web,
                })
            })
            .collect();

        let payload = json!({
            "op": "state",
            "servers": server_rows,
            "detected": detected,
            "feedback": feedback,
            "feedbackKind": feedback_kind,
            "i18n": {
                "heading": t("GitLab Accounts & Servers", "GitLab 账号与服务器"),
                "subtitle": t(
                    "All configured GitLab instances (OS Keychain + Plugin Settings)",
                    "统一展示所有已配置的 GitLab 实例（系统钥匙串 + 插件设置）",
                ),
                "detect": t("Detect Project Server", "检测项目私服"),
                "importCreds": t("Import Local Credentials", "导入本机凭证"),
                "testAll": t("Test All", "全部测试连接"),
                "pluginSettings": t("Plugin Settings", "插件设置"),
                "secServers": t("Configured Servers", "已配置服务器"),
                "secAdd": t("Add or Update GitLab Server", "添加或更新 GitLab 服务器"),
                "lblUrl": t("Server URL (scheme + host + optional port)", "服务器地址（含协议、主机与可选端口）"),
                "lblLabel": t("Label (optional)", "备注名称（可选）"),
                "lblToken": t("Personal Access Token (api, read_user — stored in OS keychain)", "个人访问令牌（api, read_user — 安全存入系统钥匙串）"),
                "saveTest": t("Save & Test Connection", "保存并测试连接"),
                "openPat": t("Open PAT Page in Browser", "在浏览器打开令牌创建页"),
                "formHint": t(
                    "Stored securely in OpenIDEA's OS keychain and bound strictly to this exact scheme, host, and port. SSH repositories still need a PAT once for GitLab REST API access.",
                    "令牌将安全保存在 OpenIDEA 系统钥匙串中，并严格绑定到此精确协议、主机与端口。SSH 仓库仍需填入一次 PAT 用于 GitLab REST API 鉴权。",
                ),
                "detectedPrefix": t("Detected project Git remote: ", "检测到项目 Git 远程地址："),
                "quickFill": t("Fill & Configure", "一键填入配置"),
                "empty": t("No GitLab servers configured yet.", "尚未配置任何 GitLab 服务器。"),
                "tokenReady": t("✓ Token bound", "✓ 已绑定令牌"),
                "needsConfirm": t("⚠ Needs origin confirmation", "⚠ 需确认旧版令牌绑定源"),
                "tokenMissing": t("✗ No token", "✗ 未配置令牌"),
                "confirmOrigin": t("Confirm Origin", "确认绑定"),
                "test": t("Test", "测试连接"),
                "updateToken": t("Update Token", "更新令牌"),
                "setToken": t("Set Token", "配置令牌"),
                "remove": t("Remove", "移除"),
                "errUrl": t("Please enter a GitLab server URL.", "请输入 GitLab 服务器地址。"),
                "errToken": t("Please enter a Personal Access Token.", "请输入个人访问令牌 (PAT)。"),
            }
        });
        let _ = host::post_tab_message(ACCOUNTS_TAB, key, &payload.to_string());
    }

    fn handle_accounts_tab_message(&mut self, key: &str, text: &str, ctx: &Invocation) {
        let Ok(req) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let mut results: HashMap<String, (bool, String)> = HashMap::new();
        match req.get("op").and_then(Value::as_str) {
            Some("ready") => {
                self.push_accounts_state(key, ctx, None, None, &results);
            }
            Some("save") => {
                let url = req.get("url").and_then(Value::as_str).unwrap_or("").trim();
                let label = req
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let token = req.get("token").and_then(Value::as_str).unwrap_or("").trim();
                match accounts::add_account(url, label, token) {
                    Ok(acc) => {
                        self.repos = None;
                        self.meta_cache.clear();
                        self.last_auto_review_branch = None;
                        host::refresh_view(MR_VIEW);
                        host::refresh_view(PIPE_VIEW);
                        host::refresh_view(ISSUE_VIEW);
                        host::refresh_view(TODO_VIEW);
                        self.refresh_status(ctx);
                        let (fb, kind) = match git::server_from_setting(Some(&acc.web))
                            .ok()
                            .and_then(|r| accounts::resolve_for_remote(&r).ok().flatten())
                            .map(|srv| api::current_user(&srv))
                        {
                            Some(Ok((u, name))) => {
                                let msg = format!("✓ @{u} ({name})");
                                results.insert(acc.web.clone(), (true, msg.clone()));
                                (format!("{} {} — {msg}", t("Saved & connected", "已保存并连接成功"), acc.web), "ok")
                            }
                            Some(Err(err)) => {
                                results.insert(acc.web.clone(), (false, err.clone()));
                                (format!("{} {} ({err})", t("Saved, but connection check failed", "已保存，但连接校验失败"), acc.web), "err")
                            }
                            None => (format!("{} {}", t("Saved account", "已保存账号"), acc.web), "ok"),
                        };
                        self.push_accounts_state(key, ctx, Some(&fb), Some(kind), &results);
                    }
                    Err(err) => {
                        self.push_accounts_state(key, ctx, Some(&err), Some("err"), &results);
                    }
                }
            }
            Some("remove") => {
                if let Some(id) = req.get("id").and_then(Value::as_str) {
                    let _ = accounts::remove_account(id);
                    self.repos = None;
                    self.meta_cache.clear();
                    host::refresh_view(MR_VIEW);
                    self.refresh_status(ctx);
                }
                self.push_accounts_state(
                    key,
                    ctx,
                    Some(t("Removed GitLab account.", "已移除 GitLab 账号。")),
                    Some("ok"),
                    &results,
                );
            }
            Some("confirm-legacy") => {
                if let Some(url) = req.get("url").and_then(Value::as_str) {
                    match accounts::bind_legacy_token_origin(url) {
                        Ok(bound) => {
                            self.repos = None;
                            self.meta_cache.clear();
                            host::refresh_view(MR_VIEW);
                            host::refresh_view(TODO_VIEW);
                            self.refresh_status(ctx);
                            let msg = format!("{} {bound}", t("Bound legacy token to", "已绑定旧版令牌到"));
                            self.push_accounts_state(key, ctx, Some(&msg), Some("ok"), &results);
                        }
                        Err(err) => {
                            self.push_accounts_state(key, ctx, Some(&err), Some("err"), &results);
                        }
                    }
                }
            }
            Some("test-one") => {
                if let Some(url) = req.get("url").and_then(Value::as_str)
                    && let Ok(servers) = accounts::all_servers()
                    && let Some(srv) = servers.into_iter().find(|s| git::same_origin(&s.remote.web, url))
                {
                    if !srv.token_ready() {
                        results.insert(
                            srv.remote.web.clone(),
                            (false, t("No token bound to this origin.", "该源尚未绑定令牌。").into()),
                        );
                    } else {
                        match api::current_user(&srv) {
                            Ok((u, name)) => {
                                results.insert(srv.remote.web.clone(), (true, format!("✓ @{u} ({name})")));
                            }
                            Err(err) => {
                                results.insert(srv.remote.web.clone(), (false, err));
                            }
                        }
                    }
                }
                self.push_accounts_state(key, ctx, None, None, &results);
            }
            Some("test-all") => {
                if let Ok(servers) = accounts::all_servers() {
                    for srv in servers {
                        if !srv.token_ready() {
                            results.insert(
                                srv.remote.web.clone(),
                                (false, t("No token bound.", "未绑定令牌。").into()),
                            );
                        } else {
                            match api::current_user(&srv) {
                                Ok((u, name)) => {
                                    results.insert(srv.remote.web.clone(), (true, format!("✓ @{u} ({name})")));
                                }
                                Err(err) => {
                                    results.insert(srv.remote.web.clone(), (false, err));
                                }
                            }
                        }
                    }
                }
                self.push_accounts_state(key, ctx, None, None, &results);
            }
            Some("detect") => {
                let _ = self.configure_detected_server(ctx, None);
                self.push_accounts_state(key, ctx, None, None, &results);
            }
            Some("import") => {
                let _ = self.import_credentials(ctx);
                self.push_accounts_state(key, ctx, None, None, &results);
            }
            Some("open-pat") => {
                let raw = req.get("url").and_then(Value::as_str).unwrap_or("https://gitlab.com");
                if let Ok(parsed) = git::server_from_setting(Some(raw)) {
                    let _ = host::open_url(&format!(
                        "{}/-/user_settings/personal_access_tokens?name=OpenIDEA&scopes=api,read_user",
                        parsed.web
                    ));
                }
            }
            Some("open-settings") => {
                let _ = host::open_settings(Some("#server"));
            }
            _ => {}
        }
    }

    fn collect_all_open_project_remotes(&self, ctx: &Invocation) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut push_unique = |remotes: Vec<(String, String)>| {
            for (name, url) in remotes {
                if !out.iter().any(|(n, u)| n == &name && u == &url) {
                    out.push((name, url));
                }
            }
        };
        if let Some(project) = ctx.project() {
            if let Some(focus) = focus_path(ctx)
                && let Ok(Some(info)) = project.vcs_repository_at(&focus)
            {
                push_unique(info.remotes);
            }
            if let Ok(remotes) = project.vcs_remotes() {
                push_unique(remotes);
            }
        }
        if let Ok(projects) = host::projects() {
            for project in projects {
                if let Ok(remotes) = project.vcs_remotes() {
                    push_unique(remotes);
                }
            }
        }
        out
    }

    /// Scans all 3 local credential sources (glab CLI, ~/.git-credentials, Git Credential Helper)
    /// and returns `(discovered_accounts, diagnostic_notes)`.
    fn scan_all_local_credentials(
        &self,
        ctx: &Invocation,
        extra_origins: &[(String, bool)],
    ) -> (Vec<accounts::DiscoveredAccount>, Vec<String>) {
        let mut out: Vec<accounts::DiscoveredAccount> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut push_account = |acc: accounts::DiscoveredAccount| {
            if git::is_https_origin(&acc.url)
                && !accounts::is_non_gitlab_host(&acc.host)
                && !out.iter().any(|e| git::same_origin(&e.url, &acc.url))
            {
                out.push(acc);
            }
        };

        // 1. glab CLI (~/.config/glab-cli/config.yml)
        match accounts::discover_from_glab() {
            Ok(list) => {
                let count = list.len();
                for acc in list {
                    push_account(acc);
                }
                notes.push(format!("glab CLI: {count}"));
            }
            Err(_) => {
                notes.push(
                    t(
                        "glab CLI: not found or no fs permission",
                        "glab CLI: 未找到配置文件或未授权读取",
                    )
                    .into(),
                );
            }
        }

        // 2. ~/.git-credentials
        match accounts::discover_from_git_credentials() {
            Ok(list) => {
                let filtered: Vec<_> = list
                    .into_iter()
                    .filter(|a| !accounts::is_non_gitlab_host(&a.host))
                    .collect();
                let count = filtered.len();
                for acc in filtered {
                    push_account(acc);
                }
                notes.push(format!("~/.git-credentials: {count}"));
            }
            Err(_) => {
                notes.push(
                    t(
                        "~/.git-credentials: not found or no fs permission",
                        "~/.git-credentials: 未找到文件或未授权读取",
                    )
                    .into(),
                );
            }
        }

        // 3. Git Credential Helper (macOS Keychain / Windows Credential Manager)
        let mut query_origins: Vec<(String, String, String)> = Vec::new();
        let mut add_query = |url: &str| {
            if let Ok(parsed) = git::server_from_setting(Some(url))
                && git::is_https_origin(&parsed.web)
                && !accounts::is_non_gitlab_host(&parsed.host)
                && let Some((scheme, authority)) = git::origin_scheme_and_authority(&parsed.web)
                && !query_origins
                    .iter()
                    .any(|(_, _, web)| git::same_origin(web, &parsed.web))
            {
                query_origins.push((scheme, authority, parsed.web));
            }
        };
        for (origin, _) in extra_origins {
            add_query(origin);
        }
        for (_, parsed, _) in
            accounts::candidate_project_remotes(&self.collect_all_open_project_remotes(ctx))
        {
            add_query(&parsed.web);
        }
        if let Some(raw) = host::setting_string("server")
            && !raw.trim().is_empty()
        {
            add_query(raw.trim());
        }
        if let Some(raw) = host::setting_string("extraServer")
            && !raw.trim().is_empty()
        {
            add_query(raw.trim());
        }
        add_query("https://gitlab.com");

        let args = vec![
            "-c".into(),
            "credential.interactive=never".into(),
            "-c".into(),
            "core.fsmonitor=false".into(),
            "credential".into(),
            "fill".into(),
        ];
        let mut helper_found = 0usize;
        let mut helper_denied = false;
        let mut queried_hosts: Vec<String> = Vec::new();
        for (scheme, authority, web) in query_origins {
            if authority.chars().any(char::is_control) {
                continue;
            }
            queried_hosts.push(web.clone());
            let stdin = format!("protocol={scheme}\nhost={authority}\n\n");
            // Always run in OpenIDEA's isolated non-repository plugin data directory
            // (`host::run_process`, cwd = None) so repository-local `.git/config`
            // credential helpers can never be selected or executed.
            let res = host::run_process("git", &args, Some(&stdin));
            match res {
                Ok(output) => {
                    if output.status == Some(0)
                        && let Some(token) = accounts::parse_git_credential_fill(&output.stdout)
                        && let Ok(parsed) = git::server_from_setting(Some(&web))
                    {
                        helper_found += 1;
                        push_account(accounts::DiscoveredAccount {
                            url: parsed.web,
                            host: parsed.host,
                            source: "Git Credential Helper".into(),
                            token,
                        });
                    }
                }
                Err(_) => {
                    helper_denied = true;
                    break;
                }
            }
        }
        if helper_denied {
            notes.push(
                t(
                    "Git Credential Helper: process:git permission not granted",
                    "Git 凭据助手: 未授予 process:git 权限",
                )
                .into(),
            );
        } else {
            notes.push(format!(
                "Git Credential Helper ({}): {helper_found}",
                queried_hosts.join(", ")
            ));
        }

        (out, notes)
    }

    fn verify_and_notify_server(&self, server: &ResolvedServer) {
        match api::current_user(server) {
            Ok((username, name)) => {
                host::notify(
                    NotificationLevel::Info,
                    "GitLab",
                    &format!(
                        "✓ {} — {} @{username} ({name})",
                        server.remote.web,
                        t("Connected as", "已连接账号")
                    ),
                );
            }
            Err(err) => {
                host::notify(
                    NotificationLevel::Warning,
                    "GitLab",
                    &format!(
                        "{} {} ({err})",
                        t("Saved credentials for", "已保存凭证但连接校验失败："),
                        server.remote.web
                    ),
                );
            }
        }
    }

    fn test_connection(&self) -> Result<Option<String>, Error> {
        let servers = accounts::all_servers().map_err(Error::from)?;
        if servers.is_empty() {
            let msg = t("No GitLab servers configured.", "尚未配置任何 GitLab 服务器。");
            host::notify(NotificationLevel::Warning, "GitLab", msg);
            return Ok(Some(msg.into()));
        }
        let mut results = Vec::new();
        let mut all_ok = true;
        for server in &servers {
            if !server.token_ready() {
                all_ok = false;
                let reason = if accounts::has_unbound_legacy_token() {
                    t(
                        "legacy token needs origin confirmation (run GitLab: Confirm Legacy Token Server)",
                        "旧版令牌需先确认绑定服务器（运行「GitLab: 确认旧版令牌绑定的服务器」）",
                    )
                } else {
                    t("no token bound", "未绑定令牌")
                };
                results.push(format!("✗ {} ({reason})", server.remote.web));
                continue;
            }
            match api::current_user(server) {
                Ok((username, _)) => {
                    results.push(format!("✓ {} (@{username})", server.remote.web));
                }
                Err(err) => {
                    all_ok = false;
                    results.push(format!("✗ {} ({err})", server.remote.web));
                }
            }
        }
        let summary = results.join(" | ");
        host::notify(
            if all_ok {
                NotificationLevel::Info
            } else {
                NotificationLevel::Warning
            },
            "GitLab",
            &summary,
        );
        Ok(Some(summary))
    }

    fn import_credentials(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let (mut discovered, mut notes) = self.scan_all_local_credentials(ctx, &[]);

        if discovered.is_empty()
            && let Some(raw) = host::input(
                t(
                    "No local credentials matched open projects. Enter a GitLab URL to query in Git Credential Helper (or Cancel)",
                    "未在已打开项目中匹配到本机凭证。可输入自建 GitLab 地址继续在系统钥匙串中查询（或取消）",
                ),
                None,
            )?
            .filter(|s| !s.trim().is_empty())
        {
            let parsed = git::server_from_setting(Some(raw.trim())).map_err(Error::from)?;
            let (extra, extra_notes) =
                self.scan_all_local_credentials(ctx, &[(parsed.web, false)]);
            discovered = extra;
            notes = extra_notes;
        }

        if discovered.is_empty() {
            let detail = format!(
                "{} ({})",
                t("No usable local GitLab credentials found.", "未找到可用的本机 GitLab 凭证。"),
                notes.join("; ")
            );
            host::notify(NotificationLevel::Warning, "GitLab", &detail);
            return Ok(Some(detail));
        }

        let items: Vec<_> = discovered
            .iter()
            .map(|d| PickItem::new(&d.url, &d.url).description(&d.source))
            .collect();
        let Some(selected) = host::pick_many(
            t(
                "Select GitLab servers to import (tokens stay in OS keychain)",
                "选择要导入的 GitLab 服务器（令牌将安全存入系统钥匙串）",
            ),
            &items,
        )? else {
            return Ok(None);
        };
        if selected.is_empty() {
            return Ok(None);
        }

        let mut imported = Vec::new();
        for url_key in selected {
            if let Some(entry) = discovered.iter().find(|d| d.url == url_key) {
                let acc = accounts::add_account(&entry.url, Some(&entry.host), &entry.token)
                    .map_err(Error::from)?;
                imported.push(acc.web);
            }
        }
        if !imported.is_empty() {
            self.repos = None;
            self.meta_cache.clear();
            self.last_auto_review_branch = None;
            host::notify(
                NotificationLevel::Info,
                "GitLab",
                &format!(
                    "{} ({}): {}",
                    t("Imported GitLab accounts", "已导入 GitLab 账号"),
                    imported.len(),
                    imported.join(", ")
                ),
            );
            host::refresh_view(MR_VIEW);
            host::refresh_view(PIPE_VIEW);
            host::refresh_view(ISSUE_VIEW);
            host::refresh_view(TODO_VIEW);
            self.refresh_status(ctx);
        }
        Ok(Some(imported.join(", ")))
    }

    fn unconfigured_or_message(
        &mut self,
        ctx: &Invocation,
        fallback: &str,
        mut buttons: Vec<Button>,
    ) -> View {
        if let Some(project) = ctx.project()
            && let Ok(remotes) = project.vcs_remotes()
            && let Some((_, parsed)) = accounts::detect_unconfigured_remote(&remotes)
        {
            self.maybe_prompt_detected_remote(ctx);
            let msg = if zh() {
                format!(
                    "检测到当前项目远程地址 {}，尚未配置为 GitLab 服务器。点击顶部「配置服务器」一键接入。",
                    parsed.web
                )
            } else {
                format!(
                    "Detected project remote {}. Click 'Configure Server' above to connect it as a GitLab instance.",
                    parsed.web
                )
            };
            buttons.push(
                Button::new("configure-server", t("Configure Server", "配置服务器"))
                    .icon("settings"),
            );
            return show(&msg, buttons, Some(&parsed.host));
        }
        show(fallback, buttons, None)
    }

    fn maybe_prompt_detected_remote(&mut self, ctx: &Invocation) {
        let Some(project) = ctx.project() else {
            return;
        };
        let remotes = focus_path(ctx)
            .as_deref()
            .and_then(|path| project.vcs_repository_at(path).ok().flatten())
            .map(|info| info.remotes)
            .filter(|r| !r.is_empty())
            .or_else(|| project.vcs_remotes().ok());
        let Some(remotes) = remotes else {
            return;
        };
        self.maybe_prompt_detected_remote_for_remotes(&remotes);
    }

    fn maybe_prompt_detected_remote_for_remotes(&mut self, remotes: &[(String, String)]) {
        let Some((_, parsed)) = accounts::detect_unconfigured_remote(remotes) else {
            return;
        };
        if self.prompted_hosts.contains(&parsed.host)
            || accounts::is_autoconfig_dismissed(&parsed.host)
        {
            return;
        }
        self.prompted_hosts.insert(parsed.host.clone());
        let body = if zh() {
            format!(
                "检测到当前仓库指向 {}，是否自动配置为 GitLab 服务器？",
                parsed.web
            )
        } else {
            format!(
                "Detected Git remote on {}. Configure it as a GitLab server?",
                parsed.web
            )
        };
        let _ = host::notify_with_actions(
            NotificationLevel::Info,
            "GitLab",
            &body,
            &[
                NotificationAction::new(
                    format!("{} {}", t("Configure", "配置"), parsed.host),
                    "configure-detected-server",
                )
                .argument(parsed.web),
                NotificationAction::new(t("Don't Ask Again", "不再提示"), "dismiss-server-prompt")
                    .argument(parsed.host),
            ],
        );
    }

    fn configure_detected_server(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let mut detected_is_ssh = false;
        let detected_web = if let Some(explicit) = arg.map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit.to_owned())
        } else {
            let remotes = self.collect_all_open_project_remotes(ctx);
            let candidates = accounts::candidate_project_remotes(&remotes);
            if candidates.is_empty() {
                host::input(
                    t(
                        "No self-managed GitLab remote detected in open projects. Enter GitLab server URL (e.g. https://gitlab.example.com)",
                        "未在已打开项目中检测到 GitLab 远程地址。请输入 GitLab 私服地址（如 https://gitlab.example.com）",
                    ),
                    None,
                )?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            } else if candidates.len() == 1 {
                detected_is_ssh = candidates[0].2;
                Some(candidates[0].1.web.clone())
            } else {
                let configured = accounts::all_servers().unwrap_or_default();
                let items: Vec<_> = candidates
                    .iter()
                    .map(|(rname, parsed, is_ssh)| {
                        let ready = configured.iter().any(|s| {
                            s.token_ready()
                                && if *is_ssh {
                                    git::same_host(&s.remote.host, &parsed.host)
                                } else {
                                    git::same_origin(&s.remote.web, &parsed.web)
                                }
                        });
                        let status = if ready {
                            t("configured", "已配置")
                        } else {
                            t("not configured", "未配置")
                        };
                        PickItem::new(&parsed.web, &parsed.web)
                            .description(&format!("{rname} · {status}"))
                    })
                    .collect();
                let chosen = host::pick(
                    t(
                        "Detected project GitLab servers",
                        "检测到以下项目 GitLab 服务器",
                    ),
                    &items,
                )?;
                if let Some(ref web) = chosen
                    && let Some((_, _, is_ssh)) =
                        candidates.iter().find(|(_, p, _)| &p.web == web)
                {
                    detected_is_ssh = *is_ssh;
                }
                chosen
            }
        };
        let Some(server_url) = detected_web else {
            return Ok(None);
        };
        let parsed = git::server_from_setting(Some(&server_url)).map_err(Error::from)?;

        // 1. Automatically check all 3 local credential sources for this exact origin
        let (discovered, _) =
            self.scan_all_local_credentials(ctx, &[(parsed.web.clone(), detected_is_ssh)]);
        let matched = discovered
            .into_iter()
            .find(|d| {
                git::same_origin(&d.url, &parsed.web)
                    || (detected_is_ssh && git::same_host(&d.host, &parsed.host))
            });

        if let Some(hit) = matched
            && host::confirm(
                &format!(
                    "{} {} ({})?",
                    t("Import detected credentials for", "导入检测到的本机凭证："),
                    hit.url,
                    hit.source
                ),
                t(
                    "The token will be stored securely in OpenIDEA's OS keychain.",
                    "令牌将安全保存到 OpenIDEA 系统钥匙串。",
                ),
            )?
        {
            let acc = accounts::add_account(&hit.url, Some(&hit.host), &hit.token)
                .map_err(Error::from)?;
            self.repos = None;
            self.meta_cache.clear();
            self.last_auto_review_branch = None;
            let remote = git::server_from_setting(Some(&acc.web)).map_err(Error::from)?;
            if let Ok(Some(srv)) = accounts::resolve_for_remote(&remote) {
                self.verify_and_notify_server(&srv);
            } else {
                host::notify(
                    NotificationLevel::Info,
                    "GitLab",
                    &format!("{} {}", t("Configured GitLab server", "已自动配置 GitLab 服务器"), acc.web),
                );
            }
            host::refresh_view(MR_VIEW);
            host::refresh_view(PIPE_VIEW);
            host::refresh_view(ISSUE_VIEW);
            self.refresh_status(ctx);
            return Ok(Some(acc.web));
        }

        // 2. Otherwise prompt user to paste PAT or open the server's PAT creation page
        let Some(action) = host::pick(
            &format!("{} {}", t("Configure GitLab server", "配置 GitLab 服务器"), parsed.web),
            &[
                PickItem::new(
                    "token",
                    t("Enter Personal Access Token…", "输入个人访问令牌 (PAT)…"),
                ),
                PickItem::new(
                    "create-token",
                    t(
                        "Open Personal Access Token page in browser",
                        "在浏览器打开该服务器的令牌创建页",
                    ),
                ),
                PickItem::new("settings", t("Open GitLab Settings…", "打开 GitLab 设置…")),
            ],
        )? else {
            return Ok(None);
        };
        match action.as_str() {
            "token" => {
                let Some(token) = host::input(
                    &format!(
                        "{} ({})",
                        t("Personal access token (api, read_user)", "个人访问令牌（api, read_user）"),
                        parsed.host
                    ),
                    None,
                )?
                .filter(|s| !s.trim().is_empty()) else {
                    return Ok(None);
                };
                let acc = accounts::add_account(&parsed.web, Some(&parsed.host), token.trim())
                    .map_err(Error::from)?;
                self.repos = None;
                self.meta_cache.clear();
                self.last_auto_review_branch = None;
                let remote = git::server_from_setting(Some(&acc.web)).map_err(Error::from)?;
                if let Ok(Some(srv)) = accounts::resolve_for_remote(&remote) {
                    self.verify_and_notify_server(&srv);
                } else {
                    host::notify(
                        NotificationLevel::Info,
                        "GitLab",
                        &format!("{} {}", t("Configured GitLab server", "已配置 GitLab 服务器"), acc.web),
                    );
                }
                host::refresh_view(MR_VIEW);
                host::refresh_view(PIPE_VIEW);
                host::refresh_view(ISSUE_VIEW);
                self.refresh_status(ctx);
                Ok(Some(acc.web))
            }
            "create-token" => {
                host::open_url(&format!(
                    "{}/-/user_settings/personal_access_tokens?name=OpenIDEA&scopes=api,read_user",
                    parsed.web
                ))?;
                Ok(None)
            }
            "settings" => {
                let _ = host::open_settings(Some("#server"));
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    // ─── Core Commands (Open/Copy, MR, Issue, Snippet, Share) ─────────────────

    fn open_on_gitlab(&mut self, ctx: &Invocation, copy: bool) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let rev =
            git::link_rev(work.branch.as_deref(), work.commit.as_deref()).ok_or_else(|| {
                Error::from(t(
                    "This repository has no branch or commit to link to.",
                    "这个仓库没有可以链接的分支或提交。",
                ))
            })?;
        let url = match &work.file {
            Some(file) => git::file_url(
                &work.server.remote.web,
                &work.server.remote.project,
                &rev,
                &file.relative,
                file.start,
                file.end,
                file.directory,
            ),
            None => git::branch_url(&work.server.remote.web, &work.server.remote.project, &rev),
        };
        if copy {
            host::copy_to_clipboard(&url).map_err(explain_and_guide)?;
            Ok(Some(
                t("Copied the GitLab link.", "已复制 GitLab 链接。").into(),
            ))
        } else {
            host::open_url(&url).map_err(explain_and_guide)?;
            Ok(None)
        }
    }

    fn create_merge_request(
        &mut self,
        ctx: &Invocation,
        override_source: Option<String>,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let source = override_source
            .or(work.branch.clone())
            .filter(|branch| git::safe_ref(branch))
            .ok_or_else(|| {
                Error::from(t(
                    "Check out a branch before creating a merge request.",
                    "创建合并请求前请先检出一个分支。",
                ))
            })?;
        // Check for unpushed commits or missing upstream before creating an MR.
        if let Some(project) = ctx.project()
            && let Ok(Some(status)) = project.vcs_status()
            && status.branch.as_deref() == Some(source.as_str())
            && (status.upstream.is_none() || status.ahead > 0)
            && host::confirm(
                t("Push current branch to GitLab first?", "先将当前分支推送到 GitLab？"),
                &format!("git push -u {} {source}", work.remote),
            )? {
                git(
                    ctx,
                    &[
                        "push".into(),
                        "-u".into(),
                        work.remote.clone(),
                        format!("HEAD:refs/heads/{source}"),
                    ],
                )?;
            }
        let meta = self.get_meta(&work)?;
        let initial_branches = api::branches(&work.server, meta.id).unwrap_or_default();
        let target = if initial_branches.is_empty() {
            host::input(t("Target branch", "目标分支"), Some(&meta.default_branch))?
        } else {
            let items: Vec<_> = initial_branches
                .iter()
                .map(|name| PickItem::new(name, name))
                .collect();
            let server_clone = work.server.clone();
            let proj_id = meta.id;
            host::pick_search(
                t("Target branch", "目标分支"),
                &items,
                false,
                |query, cursor| {
                    let page: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
                    let (names, next) = api::search_branches(&server_clone, proj_id, query, page)
                        .map_err(Error::from)?;
                    Ok(PickPage {
                        items: names.iter().map(|n| PickItem::new(n, n)).collect(),
                        next,
                    })
                },
            )?
            .and_then(|mut v| v.pop())
        };
        let Some(target) = target.filter(|branch| plain(branch)) else {
            return Ok(None);
        };
        if target == source {
            return Err(t(
                "The source and target branches are the same.",
                "源分支和目标分支相同。",
            )
            .into());
        }
        let suggested_title = ctx
            .project()
            .and_then(|p| p.vcs_log(None, 1).ok())
            .and_then(|mut logs| logs.pop())
            .map(|c| c.subject)
            .filter(|s| plain(s));
        let Some(title) = host::input(
            t("Merge request title", "合并请求标题"),
            suggested_title.as_deref(),
        )?
        .filter(|title| plain(title)) else {
            return Ok(None);
        };
        let mut default_desc = None;
        if let Some(project) = ctx.project()
            && let Ok(templates) = project.find_files(".gitlab/merge_request_templates/*.md", 50)
            && !templates.is_empty()
        {
            let mut items = vec![PickItem::new("", t("(No template)", "（不使用模板）"))];
            for path in &templates {
                let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                items.push(PickItem::new(path, name));
            }
            if let Ok(Some(chosen)) = host::pick(
                t("Merge request template (optional)", "合并请求模板（可选）"),
                &items,
            ) && !chosen.is_empty()
            {
                default_desc = project.read_file(&chosen).ok();
            }
        }
        let description = host::input_multiline(
            t("Description (optional)", "描述（可选）"),
            default_desc.as_deref(),
        )?
        .unwrap_or_default();
        let draft = match host::pick(
            t("Status", "状态"),
            &[
                PickItem::new("ready", t("Ready", "可合并")),
                PickItem::new("draft", t("Draft", "草稿")),
            ],
        )?
        .as_deref()
        {
            Some("draft") => true,
            Some("ready") => false,
            _ => return Ok(None),
        };

        // Optional metadata via API 1.26 pick_search (Reviewers / Assignees / Labels / Options).
        let mut reviewer_ids = Vec::new();
        let mut assignee_ids = Vec::new();
        let mut labels = Vec::new();
        let mut remove_source_branch = false;
        let mut squash = false;

        if let Ok(Some(extras)) = host::pick_many(
            t("Additional options (optional)", "附加选项（可选）"),
            &[
                PickItem::new("reviewers", t("Select reviewers…", "选择审查人…")),
                PickItem::new("assignees", t("Select assignees…", "选择指派人…")),
                PickItem::new("labels", t("Select labels…", "选择标签…")),
                PickItem::new(
                    "delete-branch",
                    t("Delete source branch when merged", "合并后删除源分支"),
                ),
                PickItem::new("squash", t("Squash commits when merged", "合并时压缩提交")),
            ],
        ) {
            remove_source_branch = extras.iter().any(|k| k == "delete-branch");
            squash = extras.iter().any(|k| k == "squash");
            if extras.iter().any(|k| k == "reviewers") {
                reviewer_ids = pick_users_search(
                    &work.server,
                    meta.id,
                    t("Select reviewers", "选择审查人"),
                )?;
            }
            if extras.iter().any(|k| k == "assignees") {
                assignee_ids = pick_users_search(
                    &work.server,
                    meta.id,
                    t("Select assignees", "选择指派人"),
                )?;
            }
            if extras.iter().any(|k| k == "labels") {
                labels = pick_labels_search(&work.server, meta.id)?;
            }
        }

        if !host::confirm(
            t("Create the merge request?", "创建这个合并请求？"),
            &format!("{source} → {target}\n{title}"),
        )? {
            return Ok(None);
        }
        let mr = api::create_merge_request(
            &work.server,
            meta.id,
            &api::CreateMrOptions {
                source: &source,
                target: &target,
                title: title.trim(),
                description: &description,
                draft,
                remove_source_branch,
                squash,
                assignee_ids,
                reviewer_ids,
                labels,
            },
        )
        .map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{}", t("Created", "已创建"), mr.iid),
        );
        if !mr.web_url.is_empty() {
            host::open_url(&mr.web_url)?;
        }
        host::refresh_view(MR_VIEW);
        self.refresh_status(ctx);
        Ok(None)
    }

    fn checkout(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        if let Some(project) = ctx.project()
            && let Ok(Some(status)) = project.vcs_status()
            && status.changed_files > 0
            && host::confirm(
                t(
                    "Working tree has uncommitted changes. Stash them before checking out?",
                    "工作区存在未提交改动，检出前先执行 git stash？",
                ),
                &format!("{} files changed", status.changed_files),
            )? {
                git(
                    ctx,
                    &[
                        "stash".into(),
                        "push".into(),
                        "-m".into(),
                        format!("Before GitLab MR !{iid}"),
                    ],
                )?;
            }
        let local = format!("mr-{iid}");
        git(
            ctx,
            &[
                "fetch".into(),
                work.remote.clone(),
                format!("refs/merge-requests/{iid}/head:refs/heads/{local}"),
            ],
        )?;
        git(ctx, &["checkout".into(), local.clone()])?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} {local}", t("Checked out", "已检出")),
        );
        Ok(Some(local))
    }

    fn checkout_worktree(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let root = project.root().map_err(explain_and_guide)?;
        let root_trimmed = root.trim_end_matches(['/', '\\']);
        let (parent, repo_name) = root_trimmed
            .rsplit_once(['/', '\\'])
            .unwrap_or((".", root_trimmed));
        let worktree_path = format!("{parent}/{repo_name}_MR_{iid}");
        if worktree_path.starts_with('-') {
            return Err(Error::from("Refusing to create worktree at a path starting with '-'."));
        }
        git(
            ctx,
            &[
                "fetch".into(),
                work.remote.clone(),
                format!("refs/merge-requests/{iid}/head"),
            ],
        )?;
        git(
            ctx,
            &[
                "worktree".into(),
                "add".into(),
                "--".into(),
                worktree_path.clone(),
                "FETCH_HEAD".into(),
            ],
        )?;
        let _ = host::open_project(&worktree_path, true);
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} {worktree_path}", t("Opened MR worktree at", "已在新窗口打开 MR Worktree")),
        );
        Ok(Some(worktree_path))
    }

    fn open_mr_by_url(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let Some(raw) = host::input(
            t(
                "GitLab Merge Request URL (e.g. https://gitlab.com/group/repo/-/merge_requests/42)",
                "输入 GitLab 合并请求链接（如 https://gitlab.com/group/repo/-/merge_requests/42）",
            ),
            None,
        )?
        .filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        let (remote, iid) = git::parse_mr_url(&raw).ok_or_else(|| {
            Error::from(t(
                "Not a valid GitLab merge request URL.",
                "不是有效的 GitLab 合并请求链接。",
            ))
        })?;
        let server = match accounts::resolve_for_remote(&remote).map_err(Error::from)? {
            Some(bound) => bound,
            None => {
                let Some(choice) = host::pick(
                    &format!(
                        "{} {}",
                        t(
                            "No GitLab account configured for",
                            "尚未配置此 GitLab 服务器的账号：",
                        ),
                        remote.web
                    ),
                    &[
                        PickItem::new(
                            "add",
                            &format!(
                                "{} {}",
                                t("Add GitLab account for", "为此服务器添加 GitLab 账号："),
                                remote.web
                            ),
                        ),
                        PickItem::new(
                            "anonymous",
                            t(
                                "Open without credentials (public project)",
                                "无凭证打开（仅限公开项目）",
                            ),
                        ),
                    ],
                )?
                .filter(|c| !c.is_empty()) else {
                    return Ok(None);
                };
                match choice.as_str() {
                    "add" => {
                        let Some(token) = host::input(
                            &format!(
                                "{} {}",
                                t(
                                    "Personal Access Token (api, read_user) for",
                                    "输入个人访问令牌（api, read_user）用于",
                                ),
                                remote.web
                            ),
                            None,
                        )?
                        .filter(|s| !s.trim().is_empty()) else {
                            return Ok(None);
                        };
                        accounts::add_account(&remote.web, Some(&remote.host), token.trim())
                            .map_err(Error::from)?;
                        accounts::resolve_for_remote(&remote)
                            .map_err(Error::from)?
                            .ok_or_else(|| {
                                Error::from(t(
                                    "Failed to bind credentials for this GitLab server.",
                                    "无法为此 GitLab 服务器绑定凭证。",
                                ))
                            })?
                    }
                    "anonymous" => ResolvedServer::unauthenticated(remote),
                    _ => return Ok(None),
                }
            }
        };
        let meta = api::project(&server, &server.remote.project).map_err(Error::from)?;
        let mr = api::merge_request(&server, meta.id, iid).map_err(Error::from)?;
        let (refs, changes) = api::mr_changes(&server, meta.id, iid).map_err(Error::from)?;
        let discussions = api::mr_discussions(&server, meta.id, iid).unwrap_or_default();
        let draft_notes = api::list_draft_notes(&server, meta.id, iid).unwrap_or_default();
        let active = ActiveMrReview {
            server: server.clone(),
            project_id: meta.id,
            mr_iid: iid,
            mr_title: mr.title.clone(),
            diff_refs: refs.or(mr.diff_refs),
            changes,
            discussions,
            draft_notes,
            pending_review: false,
            viewed_files: HashSet::new(),
            thread_cursor: None,
            file_cache: HashMap::new(),
        };
        review::set_active_review(active);
        host::refresh_view(MR_CHANGES_VIEW);
        let key = format!("mr:{}:{iid}", meta.id);
        let tab = WebTab {
            tab_id: DETAIL_TAB.into(),
            key: key.clone(),
            title: format!("MR !{iid}"),
            icon: Some("branch".into()),
            icon_data: None,
            params: Some(json!({ "kind": "mr", "projectId": meta.id, "iid": iid }).to_string()),
            badge: None,
            badge_tooltip: None,
            focus: true,
            placement: TabPlacement::Active,
        };
        self.detail_tabs
            .insert(key.clone(), (server.clone(), meta.id));
        host::open_web_tab(&tab)?;
        self.push_mr_detail(&key, &server, meta.id, iid)?;
        let _ = ctx;
        Ok(None)
    }

    fn select_remote(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let root = project.root().map_err(explain_and_guide)?;
        let remotes = project.vcs_remotes().map_err(explain_and_guide)?;
        if remotes.is_empty() {
            return Err(t("No Git remotes found.", "未找到 Git 远程仓库。").into());
        }
        let items: Vec<_> = remotes
            .iter()
            .map(|(name, url)| PickItem::new(name, name).description(url))
            .collect();
        let Some(chosen) = host::pick(
            t("Select GitLab remote for this project", "选择此项目关联的 GitLab 远程仓库"),
            &items,
        )? else {
            return Ok(None);
        };
        let _ = host::storage::set(&remote_pref_key(&root), &chosen);
        self.meta_cache.clear();
        self.last_auto_review_branch = None;
        host::refresh_view(MR_VIEW);
        host::refresh_view(PIPE_VIEW);
        host::refresh_view(ISSUE_VIEW);
        self.refresh_status(ctx);
        Ok(Some(chosen))
    }

    fn auto_load_branch_mr_review(&mut self, ctx: &Invocation) {
        let Ok(work) = work(ctx) else {
            return;
        };
        if !work.server.token_ready() {
            return;
        }
        let Some(branch) = work.branch.clone() else {
            return;
        };
        let root = ctx
            .project()
            .and_then(|p| p.root().ok())
            .unwrap_or_default();
        let key = (root, branch.clone());
        if self.last_auto_review_branch.as_ref() == Some(&key) {
            return;
        }
        self.last_auto_review_branch = Some(key);
        let Ok(meta) = self.get_meta(&work) else {
            return;
        };
        let mr_opt = if let Some(iid) = git::mr_iid_from_branch(&branch) {
            api::merge_request(&work.server, meta.id, iid).ok()
        } else {
            api::merge_requests(&work.server, meta.id, "opened", None, Some(&branch))
                .ok()
                .and_then(|mut list| list.drain(..).next())
        };
        let Some(mr) = mr_opt else {
            return;
        };
        let Ok((refs, changes)) = api::mr_changes(&work.server, meta.id, mr.iid) else {
            return;
        };
        let discussions = api::mr_discussions(&work.server, meta.id, mr.iid).unwrap_or_default();
        let draft_notes = api::list_draft_notes(&work.server, meta.id, mr.iid).unwrap_or_default();
        review::set_active_review(ActiveMrReview {
            server: work.server,
            project_id: meta.id,
            mr_iid: mr.iid,
            mr_title: mr.title,
            diff_refs: refs.or(mr.diff_refs),
            changes,
            discussions,
            draft_notes,
            pending_review: false,
            viewed_files: HashSet::new(),
            thread_cursor: None,
            file_cache: HashMap::new(),
        });
        host::refresh_view(MR_CHANGES_VIEW);
        if let Some(editor) = ctx.editor() {
            self.decorate_open_file(&editor.path(), ctx);
        }
    }

    fn step_thread(&self, forward: bool) -> Result<Option<String>, Error> {
        let (path, line, idx, total) = review::step_unresolved_thread(forward)?;
        Ok(Some(format!("Thread {idx}/{total} · {path}:{line}")))
    }

    fn toggle_pending_review(&self) -> Result<Option<String>, Error> {
        let Some(on) = review::toggle_pending_mode() else {
            return Err(t("Open a merge request review first.", "请先打开一个合并请求审查。").into());
        };
        host::refresh_view(MR_CHANGES_VIEW);
        let msg = if on {
            t(
                "Pending review ON: diff comments are saved as drafts until submitted.",
                "批量审查模式已开启：行级评论将存为草稿，直到统一提交。",
            )
        } else {
            t(
                "Pending review OFF: diff comments publish immediately.",
                "批量审查模式已关闭：行级评论将立即发布。",
            )
        };
        host::notify(NotificationLevel::Info, "GitLab", msg);
        Ok(Some(msg.into()))
    }

    fn submit_pending_review(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let iid = self.resolve_mr_iid(ctx, arg)?;
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        api::publish_draft_notes(&work.server, meta.id, iid).map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Submitted pending review for", "已提交批量审查评论")),
        );
        host::refresh_view(MR_CHANGES_VIEW);
        Ok(None)
    }

    fn discard_pending_review(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let iid = self.resolve_mr_iid(ctx, arg)?;
        if !host::confirm(
            t("Discard all pending review comments?", "丢弃所有待提交的审查评论？"),
            &format!("!{iid}"),
        )? {
            return Ok(None);
        }
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let drafts = api::list_draft_notes(&work.server, meta.id, iid).unwrap_or_default();
        for d in drafts {
            let _ = api::delete_draft_note(&work.server, meta.id, iid, d.id);
        }
        host::refresh_view(MR_CHANGES_VIEW);
        Ok(Some(t("Discarded pending review comments.", "已丢弃待提交的审查评论。").into()))
    }

    fn apply_suggestion_locally(
        &self,
        ctx: &Invocation,
        rel_path: &str,
        line: u32,
        note_body: &str,
    ) -> Result<(), Error> {
        let Some((above, below, replacement)) = api::extract_suggestion(note_body) else {
            return Err(t("No suggestion block found in comment.", "该评论不包含代码建议块。").into());
        };
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let text = project.read_file(rel_path).map_err(explain_and_guide)?;
        let updated = review::apply_suggestion_to_text(&text, line, above, below, &replacement)
            .ok_or_else(|| {
                Error::from(t(
                    "Could not apply suggestion: target line is out of range.",
                    "无法应用建议：目标行号超出文件范围。",
                ))
            })?;
        project
            .write_file(rel_path, &updated)
            .map_err(explain_and_guide)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} {rel_path}:{line}", t("Applied suggestion to", "已将代码建议应用至")),
        );
        Ok(())
    }

    fn approve_mr(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        if !host::confirm(
            t("Approve this merge request?", "批准这个合并请求？"),
            &format!("!{iid}"),
        )? {
            return Ok(None);
        }
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        api::approve(&work.server, meta.id, iid).map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Approved", "已批准")),
        );
        host::refresh_view(MR_VIEW);
        Ok(None)
    }

    fn unapprove_mr(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        if !host::confirm(
            t("Revoke approval for this merge request?", "取消批准这个合并请求？"),
            &format!("!{iid}"),
        )? {
            return Ok(None);
        }
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        api::unapprove(&work.server, meta.id, iid).map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Unapproved", "已取消批准")),
        );
        host::refresh_view(MR_VIEW);
        Ok(None)
    }

    fn merge_mr(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        let mut opts = api::MergeMrOptions::default();
        if let Ok(Some(chosen)) = host::pick_many(
            t("Merge options (optional)", "合并选项（可选）"),
            &[
                PickItem::new("squash", t("Squash commits", "压缩提交 (Squash)")),
                PickItem::new("delete-branch", t("Delete source branch", "删除源分支")),
                PickItem::new(
                    "mwps",
                    t(
                        "Merge when pipeline succeeds",
                        "流水线成功后自动合并 (MWPS)",
                    ),
                ),
            ],
        ) {
            opts.squash = chosen.iter().any(|k| k == "squash");
            opts.remove_source_branch = chosen.iter().any(|k| k == "delete-branch");
            opts.merge_when_pipeline_succeeds = chosen.iter().any(|k| k == "mwps");
        }
        if !host::confirm(
            t("Merge this merge request?", "合并这个合并请求？"),
            &format!("!{iid}"),
        )? {
            return Ok(None);
        }
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        api::merge(&work.server, meta.id, iid, &opts).map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Merged", "已合并")),
        );
        host::refresh_view(MR_VIEW);
        self.refresh_status(ctx);
        Ok(None)
    }

    fn resolve_mr_iid(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<u64, Error> {
        if let Some(iid) = arg
            .and_then(|s| s.strip_prefix("mr:").unwrap_or(s).parse::<u64>().ok())
            .or(self.selected_mr)
        {
            return Ok(iid);
        }
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let mrs = api::merge_requests(&work.server, meta.id, "opened", None, None)
            .map_err(Error::from)?;
        if mrs.is_empty() {
            return Err(t("There is no open merge request.", "没有打开的合并请求。").into());
        }
        let items: Vec<_> = mrs
            .iter()
            .map(|mr| {
                PickItem::new(&mr.iid.to_string(), &format!("!{} {}", mr.iid, mr.title))
                    .description(&format!("{} → {}", mr.source, mr.target))
            })
            .collect();
        host::pick(t("Merge request", "合并请求"), &items)?
            .and_then(|iid| iid.parse().ok())
            .ok_or(Error::Cancelled)
    }

    fn resolve_issue_iid(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<u64, Error> {
        if let Some(iid) = arg
            .and_then(|s| s.strip_prefix("issue:").unwrap_or(s).parse::<u64>().ok())
            .or(self.selected_issue)
        {
            return Ok(iid);
        }
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let issues = api::issues(&work.server, meta.id, "opened", None).map_err(Error::from)?;
        if issues.is_empty() {
            return Err(t("There is no open issue.", "没有打开的议题。").into());
        }
        let items: Vec<_> = issues
            .iter()
            .map(|i| PickItem::new(&i.iid.to_string(), &format!("#{} {}", i.iid, i.title)))
            .collect();
        host::pick(t("Issue", "议题"), &items)?
            .and_then(|iid| iid.parse().ok())
            .ok_or(Error::Cancelled)
    }

    fn resolve_job_id(&self, arg: Option<&str>) -> Result<u64, Error> {
        arg.and_then(|s| s.strip_prefix("job:").unwrap_or(s).parse::<u64>().ok())
            .or(self.selected_job)
            .ok_or_else(|| Error::from(t("Select a CI job first.", "请先选择一个 CI 任务。")))
    }

    fn create_issue(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let Some(title) =
            host::input(t("Issue title", "议题标题"), None)?.filter(|title| plain(title))
        else {
            return Ok(None);
        };
        let description = host::input_multiline(t("Description (optional)", "描述（可选）"), None)?
            .unwrap_or_default();
        let mut labels = Vec::new();
        let mut assignee_ids = Vec::new();
        let mut milestone_id = None;
        if let Ok(Some(extras)) = host::pick_many(
            t("Issue metadata (optional)", "议题附加项（可选）"),
            &[
                PickItem::new("labels", t("Select labels…", "选择标签…")),
                PickItem::new("assignees", t("Select assignees…", "选择指派人…")),
                PickItem::new("milestone", t("Select milestone…", "选择里程碑…")),
            ],
        ) {
            if extras.iter().any(|k| k == "labels") {
                labels = pick_labels_search(&work.server, meta.id)?;
            }
            if extras.iter().any(|k| k == "assignees") {
                assignee_ids = pick_users_search(
                    &work.server,
                    meta.id,
                    t("Select assignees", "选择指派人"),
                )?;
            }
            if extras.iter().any(|k| k == "milestone") {
                let ms = api::milestones(&work.server, meta.id).unwrap_or_default();
                if !ms.is_empty() {
                    let items: Vec<_> = ms
                        .iter()
                        .map(|m| PickItem::new(&m.id.to_string(), &m.title))
                        .collect();
                    milestone_id = host::pick(t("Milestone", "里程碑"), &items)?
                        .and_then(|s| s.parse().ok());
                }
            }
        }
        let issue = api::create_issue(
            &work.server,
            meta.id,
            &api::CreateIssueOptions {
                title: title.trim(),
                description: &description,
                labels,
                assignee_ids,
                milestone_id,
            },
        )
        .map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} #{}", t("Created", "已创建"), issue.iid),
        );
        if !issue.web_url.is_empty() {
            host::open_url(&issue.web_url)?;
        }
        host::refresh_view(ISSUE_VIEW);
        Ok(None)
    }

    fn create_snippet(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let (name, content) = selected_text(ctx)?;
        if content.trim().is_empty() {
            return Err(t(
                "Select some text, or put the caret on a line.",
                "请先选中文本，或把光标放在一行上。",
            )
            .into());
        }
        if content.len() > 1_000_000 {
            return Err(t("The selection is larger than 1 MiB.", "选区超过 1 MiB。").into());
        }
        let Some(title) = host::input(t("Snippet title", "代码片段标题"), Some(&name))?
            .filter(|title| plain(title))
        else {
            return Ok(None);
        };
        let visibility = host::pick(
            t("Visibility", "可见性"),
            &[
                PickItem::new("private", t("Private", "私有")),
                PickItem::new("internal", t("Internal", "内部")),
                PickItem::new("public", t("Public", "公开")),
            ],
        )?
        .unwrap_or_else(|| "private".into());
        let (server, project_id) = match work(ctx) {
            Ok(w) => {
                let meta = self.get_meta(&w)?;
                (w.server, Some(meta.id))
            }
            Err(_) => (accounts::default_server().map_err(Error::from)?, None),
        };
        let url = api::create_snippet(
            &server,
            project_id,
            title.trim(),
            &visibility,
            &name,
            &content,
        )
        .map_err(Error::from)?;
        host::open_url(&url)?;
        Ok(None)
    }

    fn share_project(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let server = accounts::default_server().map_err(Error::from)?;
        let remotes = project.vcs_remotes().map_err(explain_and_guide)?;
        if let Ok((remote, resolved)) = accounts::match_any_remote(&remotes) {
            let url = format!("{}/{}", resolved.remote.web, resolved.remote.project);
            host::open_url(&url)?;
            return Ok(Some(format!(
                "{} ({remote})",
                t(
                    "This project is already on GitLab.",
                    "这个项目已经在 GitLab 上。"
                )
            )));
        }
        let status = project
            .vcs_status()
            .map_err(explain_and_guide)?
            .ok_or_else(|| {
                Error::from(t(
                    "This folder is not a Git repository.",
                    "这个文件夹不是 Git 仓库。",
                ))
            })?;
        let branch = status
            .branch
            .filter(|branch| git::safe_ref(branch))
            .ok_or_else(|| {
                Error::from(t(
                    "Check out a branch before sharing the project.",
                    "分享项目前请先检出一个分支。",
                ))
            })?;
        let root = project.root().map_err(explain_and_guide)?;
        let suggested = root.rsplit(['/', '\\']).next().unwrap_or("project");
        let Some(name) = host::input(t("Project name", "项目名称"), Some(suggested))?
            .filter(|name| valid_project_name(name))
        else {
            return Ok(None);
        };
        let visibility = host::pick(
            t("Visibility", "可见性"),
            &[
                PickItem::new("private", t("Private", "私有")),
                PickItem::new("internal", t("Internal", "内部")),
                PickItem::new("public", t("Public", "公开")),
            ],
        )?;
        let Some(visibility) = visibility else {
            return Ok(None);
        };
        if !host::confirm(
            t(
                "Create the GitLab project and push this branch?",
                "创建 GitLab 项目并推送当前分支？",
            ),
            &format!("{name} ({visibility})"),
        )? {
            return Ok(None);
        }
        let url = api::create_project(&server, name.trim(), &visibility).map_err(Error::from)?;
        let Some(created) =
            git::parse_remote(&url).filter(|_| usable_clone_url(&url, &server.remote.host))
        else {
            return Err(t(
                "GitLab returned a repository URL this plugin will not pass to git.",
                "GitLab 返回的仓库地址不能交给 git。",
            )
            .into());
        };
        let page = format!("{}/{}", server.remote.web, created.project);
        let remote = if remotes.iter().any(|(remote, _)| remote == "origin") {
            "gitlab"
        } else {
            "origin"
        };
        git(ctx, &["remote".into(), "add".into(), remote.into(), url])?;
        git(
            ctx,
            &[
                "push".into(),
                "-u".into(),
                remote.into(),
                format!("HEAD:refs/heads/{branch}"),
            ],
        )?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            t("Shared the project.", "已分享项目。"),
        );
        host::open_url(&page)?;
        Ok(None)
    }

    fn create_token(&mut self) -> Result<Option<String>, Error> {
        let server = accounts::default_server().map_err(Error::from)?;
        host::open_url(&format!(
            "{}/-/user_settings/personal_access_tokens?name=OpenIDEA&scopes=api,read_user",
            server.remote.web
        ))?;
        Ok(None)
    }

    // ─── To-Do List, CI Lint, Commit Issue Picker, Snippets, Releases, OAuth ─

    fn render_todos(&mut self, _ctx: &Invocation) -> Result<View, Error> {
        let buttons = todo_buttons();
        let server = match accounts::default_server() {
            Ok(s) => s,
            Err(e) => return Ok(show(&e, buttons, None)),
        };
        if !server.token_ready() {
            let _ = host::set_view_badge(TODO_VIEW, None);
            let msg = if accounts::has_unbound_legacy_token() {
                t(
                    "Confirm which GitLab server your saved Settings token belongs to (run GitLab: Confirm Legacy Token Server or add a per-origin account).",
                    "请先确认设置中已保存的旧版令牌所属的 GitLab 服务器（运行「GitLab: 确认旧版令牌绑定的服务器」或添加独立账号）。",
                )
            } else {
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                )
            };
            return Ok(show(
                msg,
                with_settings_button(buttons),
                Some(&server.remote.host),
            ));
        }
        let todos = match api::todos(&server) {
            Ok(list) => list,
            Err(err) => return Ok(show(&err, buttons, Some(&server.remote.host))),
        };
        let badge = (!todos.is_empty()).then(|| todos.len().to_string());
        let _ = host::set_view_badge(TODO_VIEW, badge.as_deref());
        self.todos_cache = todos.clone();
        if todos.is_empty() {
            self.view_links.remove(TODO_VIEW);
            return Ok(show(
                t("No pending GitLab to-dos.", "没有待处理的 GitLab 待办事项。"),
                buttons,
                Some(&server.remote.host),
            ));
        }
        let mut items = Vec::new();
        let mut links = HashMap::new();
        for todo in todos {
            let key = format!("todo:{}", todo.id);
            let label = match todo.target_iid {
                Some(iid) if todo.target_type == "MergeRequest" => format!("!{iid} {}", todo.title),
                Some(iid) if todo.target_type == "Issue" => format!("#{iid} {}", todo.title),
                _ => todo.title.clone(),
            };
            let detail = format!("{} · {} · {}", todo.action_name, todo.author, todo.project_path);
            items.push(ListItem::new(&key, &label).icon("bell").detail(&detail));
            links.insert(key, todo.target_url);
        }
        self.view_links.insert(TODO_VIEW.into(), links);
        Ok(with_buttons(View::new(Body::List(items)), buttons).status(&server.remote.host))
    }

    fn mark_todo_done(
        &mut self,
        _ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let Some(id) = arg
            .and_then(|s| s.strip_prefix("todo:").unwrap_or(s).parse::<u64>().ok())
            .or(self.selected_todo)
        else {
            return Err(t("Select a to-do item first.", "请先选择一个待办事项。").into());
        };
        let server = accounts::default_server().map_err(Error::from)?;
        api::mark_todo_done(&server, id).map_err(Error::from)?;
        host::refresh_view(TODO_VIEW);
        Ok(Some(t("Marked to-do as done.", "已标记待办为已完成。").into()))
    }

    fn mark_all_todos_done(&mut self, _ctx: &Invocation) -> Result<Option<String>, Error> {
        if !host::confirm(
            t("Mark all GitLab to-dos as done?", "将所有 GitLab 待办标记为已完成？"),
            "",
        )? {
            return Ok(None);
        }
        let server = accounts::default_server().map_err(Error::from)?;
        api::mark_all_todos_done(&server).map_err(Error::from)?;
        host::refresh_view(TODO_VIEW);
        Ok(Some(t("Marked all to-dos as done.", "已将所有待办标记为已完成。").into()))
    }

    fn lint_gitlab_ci(
        &mut self,
        ctx: &Invocation,
        show_merged: bool,
    ) -> Result<Option<String>, Error> {
        let target_path = ctx
            .editor()
            .map(|e| e.path())
            .filter(|p| editor_extras::is_gitlab_ci_path(p))
            .or_else(|| {
                let project = ctx.project()?;
                let root = project.root().ok()?;
                let yml = format!("{root}/.gitlab-ci.yml");
                if project.exists(&yml).unwrap_or(false) {
                    Some(yml)
                } else {
                    let yaml = format!("{root}/.gitlab-ci.yaml");
                    project.exists(&yaml).unwrap_or(false).then_some(yaml)
                }
            })
            .ok_or_else(|| {
                Error::from(t(
                    "Open or add a .gitlab-ci.yml file first.",
                    "请先打开或创建 .gitlab-ci.yml 文件。",
                ))
            })?;
        self.lint_gitlab_ci_at(&target_path, ctx, show_merged)
    }

    fn lint_gitlab_ci_at(
        &mut self,
        path: &str,
        ctx: &Invocation,
        show_merged: bool,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let content = project.read_file(path).map_err(explain_and_guide)?;
        let result = api::ci_lint(&work.server, meta.id, &content).map_err(Error::from)?;
        let diags = editor_extras::ci_lint_to_diagnostics(&content, &result);
        let _ = host::publish_diagnostics(path, &diags);
        if show_merged {
            let merged = result
                .merged_yaml
                .unwrap_or_else(|| "# GitLab did not return merged_yaml.\n".into());
            host::open_content_tab(&ContentTab {
                key: format!("gitlab-ci-merged:{}", meta.id),
                title: t("Merged .gitlab-ci.yml", "合并后的 .gitlab-ci.yml").into(),
                file_name: Some("gitlab-ci-merged.yml".into()),
                language: Some("yaml".into()),
                content: merged,
                read_only: true,
                actions: Vec::new(),
            })?;
            return Ok(None);
        }
        if result.valid {
            let msg = if result.warnings.is_empty() {
                t(".gitlab-ci.yml is valid.", ".gitlab-ci.yml 校验通过。").to_owned()
            } else {
                format!(
                    "{} ({} warnings)",
                    t(".gitlab-ci.yml is valid", ".gitlab-ci.yml 校验通过"),
                    result.warnings.len()
                )
            };
            host::notify(NotificationLevel::Info, "GitLab CI Lint", &msg);
            Ok(Some(msg))
        } else {
            let msg = format!(
                "{}: {}",
                t(".gitlab-ci.yml has errors", ".gitlab-ci.yml 存在错误"),
                result.errors.join("; ")
            );
            host::notify(NotificationLevel::Error, "GitLab CI Lint", &msg);
            Ok(Some(msg))
        }
    }

    fn view_latest_job_log(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let Some(job_name) = arg.filter(|s| !s.is_empty()) else {
            return Err(t("No CI job name provided.", "未提供 CI 任务名。").into());
        };
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let pipes = api::pipelines(&work.server, meta.id, work.branch.as_deref())
            .or_else(|_| api::pipelines(&work.server, meta.id, None))
            .map_err(Error::from)?;
        for pipe in pipes.into_iter().take(5) {
            if let Ok(jobs) = api::pipeline_jobs(&work.server, meta.id, pipe.id)
                && let Some(job) = jobs.into_iter().find(|j| j.name == job_name)
            {
                self.open_job_log(ctx, job.id)?;
                return Ok(None);
            }
        }
        Err(format!(
            "{}: {job_name}",
            t("No recent CI job found for", "未找到最近的 CI 任务")
        )
        .into())
    }

    fn open_job_artifacts(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let job_id = self.resolve_job_id(arg)?;
        let work = work(ctx)?;
        let url = format!(
            "{}/{}/-/jobs/{job_id}/artifacts/browse",
            work.server.remote.web, work.server.remote.project
        );
        host::open_url(&url)?;
        Ok(None)
    }

    fn insert_issue_in_commit(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let Some(draft) = host::pending_commit().map_err(explain_and_guide)? else {
            return Err(t("No pending commit found.", "当前没有待提交的更改。").into());
        };
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let (initial, _) = api::search_issues(&work.server, meta.id, "", 1).unwrap_or_default();
        let initial_items: Vec<_> = initial
            .iter()
            .map(|i| PickItem::new(&i.iid.to_string(), &format!("#{} {}", i.iid, i.title)))
            .collect();
        let server_clone = work.server.clone();
        let proj_id = meta.id;
        let chosen = host::pick_search(
            t("Select GitLab Issue to reference", "选择要关联的 GitLab 议题"),
            &initial_items,
            false,
            |query, cursor| {
                let page: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
                let (issues, next) = api::search_issues(&server_clone, proj_id, query, page)
                    .map_err(Error::from)?;
                Ok(PickPage {
                    items: issues
                        .iter()
                        .map(|i| {
                            PickItem::new(&i.iid.to_string(), &format!("#{} {}", i.iid, i.title))
                        })
                        .collect(),
                    next,
                })
            },
        )?
        .and_then(|mut v| v.pop());
        let Some(iid) = chosen else {
            return Ok(None);
        };
        let relation = host::pick(
            t("Reference type", "关联方式"),
            &[
                PickItem::new("Closes", &format!("Closes #{iid}")),
                PickItem::new("Fixes", &format!("Fixes #{iid}")),
                PickItem::new("Refs", &format!("Refs #{iid}")),
            ],
        )?
        .unwrap_or_else(|| "Refs".into());
        let line = format!("{relation} #{iid}");
        let new_msg = if draft.message.trim().is_empty() {
            line
        } else if draft.message.ends_with('\n') {
            format!("{}{line}\n", draft.message)
        } else {
            format!("{}\n\n{line}\n", draft.message)
        };
        host::set_commit_message(draft.revision, &new_msg).map_err(explain_and_guide)?;
        Ok(None)
    }

    fn decorate_open_file(&mut self, path: &str, ctx: &Invocation) {
        let Ok(work) = work(ctx) else {
            return;
        };
        let Some(project) = ctx.project() else {
            return;
        };
        let Ok(text) = project.read_file(path) else {
            return;
        };
        let ref_decs = editor_extras::ref_decorations(
            &work.server.remote.web,
            &work.server.remote.project,
            &text,
        );
        let _ = host::set_actionable_decorations(path, editor_extras::REF_DECORATION_SET, &ref_decs);

        // If an active MR review session is loaded, also show unresolved review comments in local editor.
        if let Some(active) = review::active_review_snapshot()
            && let Ok(root) = project.root()
                && let Some(rel) = strip_root(&root, path)
            {
                let comment_decs = editor_extras::mr_comment_decorations(
                    active.mr_iid,
                    &rel,
                    &active.discussions,
                );
                let _ = host::set_actionable_decorations(
                    path,
                    editor_extras::MR_COMMENT_DECORATION_SET,
                    &comment_decs,
                );
            }
    }

    fn rebase_mr(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        api::rebase_merge_request(&work.server, meta.id, iid).map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Started rebase for", "已触发变基")),
        );
        host::refresh_view(MR_VIEW);
        Ok(None)
    }

    fn browse_snippets(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let (server, project_id) = match work(ctx) {
            Ok(w) => {
                let meta = self.get_meta(&w)?;
                (w.server, Some(meta.id))
            }
            Err(_) => (accounts::default_server().map_err(Error::from)?, None),
        };
        let snippets = api::list_snippets(&server, project_id).map_err(Error::from)?;
        if snippets.is_empty() {
            return Ok(Some(t("No snippets found.", "未找到代码片段。").into()));
        }
        let items: Vec<_> = snippets
            .iter()
            .map(|s| {
                PickItem::new(&s.id.to_string(), &s.title)
                    .description(&format!("{} ({})", s.file_name, s.visibility))
            })
            .collect();
        let Some(chosen) = host::pick(t("GitLab Snippets", "GitLab 代码片段"), &items)? else {
            return Ok(None);
        };
        let Some(snippet) = snippets.into_iter().find(|s| s.id.to_string() == chosen) else {
            return Ok(None);
        };
        let action = host::pick(
            &snippet.title,
            &[
                PickItem::new("insert", t("Insert into active editor", "插入当前编辑器")),
                PickItem::new("preview", t("Preview in read-only tab", "在只读标签页预览")),
                PickItem::new("open", t("Open on GitLab", "在 GitLab 打开")),
            ],
        )?;
        match action.as_deref() {
            Some("insert") => {
                let raw = api::snippet_raw(&server, project_id, snippet.id).map_err(Error::from)?;
                let editor = ctx
                    .editor()
                    .ok_or_else(|| Error::from(t("Focus an editor first.", "请先聚焦一个编辑器。")))?;
                let doc = editor.document().map_err(explain_and_guide)?;
                let pos = editor
                    .selections()
                    .ok()
                    .and_then(|s| s.first().copied())
                    .unwrap_or_else(|| Range::new(Position::new(0, 0), Position::new(0, 0)));
                let _ = editor
                    .apply_edits(doc.version, &[TextEdit { range: pos, text: raw }])
                    .map_err(explain_and_guide)?;
            }
            Some("preview") => {
                let raw = api::snippet_raw(&server, project_id, snippet.id).map_err(Error::from)?;
                host::open_content_tab(&ContentTab {
                    key: format!("gitlab-snippet:{}", snippet.id),
                    title: snippet.title,
                    file_name: (!snippet.file_name.is_empty()).then_some(snippet.file_name),
                    language: None,
                    content: raw,
                    read_only: true,
                    actions: Vec::new(),
                })?;
            }
            Some("open")
                if !snippet.web_url.is_empty() => {
                    host::open_url(&snippet.web_url)?;
                }
            _ => {}
        }
        Ok(None)
    }

    fn show_releases(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let releases = api::releases(&work.server, meta.id).map_err(Error::from)?;
        if releases.is_empty() {
            return Ok(Some(t("No releases found.", "没有发布版本。").into()));
        }
        let items: Vec<_> = releases
            .iter()
            .map(|r| {
                PickItem::new(&r.tag_name, &format!("{} — {}", r.tag_name, r.name))
                    .description(&r.released_at)
            })
            .collect();
        if let Some(tag) = host::pick(t("GitLab Releases", "GitLab 发布版本"), &items)?
            && let Some(rel) = releases.into_iter().find(|r| r.tag_name == tag)
            && !rel.web_url.is_empty()
        {
            host::open_url(&rel.web_url)?;
        }
        Ok(None)
    }

    fn create_release(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let Some(tag) = host::input(t("Tag name (e.g. v1.0.0)", "标签名（如 v1.0.0）"), None)?
            .filter(|s| plain(s))
        else {
            return Ok(None);
        };
        let name = host::input(t("Release title", "发布标题"), Some(tag.trim()))?
            .filter(|s| plain(s))
            .unwrap_or_else(|| tag.clone());
        let description = host::input_multiline(t("Release notes (optional)", "发布说明（可选）"), None)?
            .unwrap_or_default();
        let rel = api::create_release(
            &work.server,
            meta.id,
            tag.trim(),
            name.trim(),
            &description,
            work.branch.as_deref(),
        )
        .map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} {}", t("Created release", "已创建发布版本"), rel.tag_name),
        );
        if !rel.web_url.is_empty() {
            host::open_url(&rel.web_url)?;
        }
        Ok(None)
    }

    fn show_environments(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let envs = api::environments(&work.server, meta.id).map_err(Error::from)?;
        if envs.is_empty() {
            return Ok(Some(t("No environments found.", "没有部署环境。").into()));
        }
        let items: Vec<_> = envs
            .iter()
            .map(|e| {
                let mut item = PickItem::new(&e.id.to_string(), &e.name);
                if let Some(url) = &e.external_url {
                    item = item.description(url);
                }
                item
            })
            .collect();
        if let Some(chosen) = host::pick(t("GitLab Environments", "GitLab 部署环境"), &items)?
            && let Some(env) = envs.into_iter().find(|e| e.id.to_string() == chosen)
        {
            let url = env.external_url.unwrap_or_else(|| {
                format!(
                    "{}/{}/-/environments/{}",
                    work.server.remote.web, work.server.remote.project, env.id
                )
            });
            host::open_url(&url)?;
        }
        Ok(None)
    }

    fn oauth_login(&mut self) -> Result<Option<String>, Error> {
        let server = accounts::default_server().map_err(Error::from)?;
        if !git::is_https_origin(&server.remote.web) {
            return Err(format!(
                "HTTPS is required for GitLab OAuth sign-in. Use {} instead of {}.",
                git::suggest_https_origin(&server.remote.web),
                server.remote.web
            )
            .into());
        }
        let client_id = host::setting_string("oauthClientId")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if client_id.is_empty() {
            let _ = host::open_settings(Some("#oauthClientId"));
            return Err(t(
                "Set OAuth Application ID in Settings › Plugins › GitLab first.",
                "请先在「设置 › 插件 › GitLab」填写 OAuth Application ID。",
            )
            .into());
        }
        let loopback = host::begin_loopback_port("/callback", 19471).map_err(explain_and_guide)?;
        let redirect_uri = loopback.redirect_uri();
        let (verifier, challenge, state) = generate_oauth_pkce_and_state()?;
        let auth_url = format!(
            "{}/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&scope=api+read_user&state={}&code_challenge={}&code_challenge_method=S256",
            server.remote.web,
            git::encode_component(&client_id),
            git::encode_component(&redirect_uri),
            git::encode_component(&state),
            git::encode_component(&challenge),
        );
        host::open_url(&auth_url)?;
        let Some(callback_query) = loopback.wait(120_000).map_err(explain_and_guide)? else {
            return Err(t("OAuth login timed out.", "OAuth 登录超时。").into());
        };
        self.complete_oauth_callback(
            &server,
            &client_id,
            &redirect_uri,
            &verifier,
            &state,
            &callback_query,
        )?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            t("Signed in to GitLab via OAuth.", "已通过 OAuth 登录 GitLab。"),
        );
        host::refresh_view(MR_VIEW);
        host::refresh_view(TODO_VIEW);
        Ok(None)
    }

    fn complete_oauth_callback(
        &mut self,
        server: &ResolvedServer,
        client_id: &str,
        redirect_uri: &str,
        verifier: &str,
        expected_state: &str,
        callback_query: &str,
    ) -> Result<(), Error> {
        let code = validate_oauth_callback(callback_query, expected_state)?;
        let token = api::exchange_oauth_code(
            &server.remote.web,
            client_id,
            &code,
            redirect_uri,
            verifier,
        )
        .map_err(Error::from)?;
        accounts::add_account(&server.remote.web, Some(&server.label), &token)
            .map_err(Error::from)?;
        self.repos = None;
        self.meta_cache.clear();
        Ok(())
    }

    // ─── v0.4.0 Commands: Line Blame → MR, Test Report, CI Vars, Protected Branches, Issue → MR, Wiki ─

    fn open_line_mr(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let file = work.file.as_ref().ok_or_else(|| {
            Error::from(t(
                "Focus a file line in the editor first.",
                "请先在编辑器中定位到代码行。",
            ))
        })?;
        if file.directory || file.relative.starts_with('-') || file.relative.contains('\0') {
            return Err(t(
                "Focus a file line in the editor first.",
                "请先在编辑器中定位到代码行。",
            )
            .into());
        }
        let line = file.start.unwrap_or(1).max(1);
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let out = project
            .run_process(
                "git",
                &[
                    "log".into(),
                    "-n".into(),
                    "1".into(),
                    format!("-L{line},{line}:{}", file.relative),
                    "--format=%H".into(),
                    "--no-patch".into(),
                ],
                None,
            )
            .map_err(explain_and_guide)?;
        let sha = out
            .stdout
            .lines()
            .map(str::trim)
            .find(|l| l.len() >= 7 && l.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| {
                Error::from(t(
                    "Could not find a committed Git SHA for this line.",
                    "未找到该代码行对应的已提交 Git Commit。",
                ))
            })?;
        let meta = self.get_meta(&work)?;
        let mrs = api::commit_merge_requests(&work.server, meta.id, sha).map_err(Error::from)?;
        if mrs.is_empty() {
            let msg = format!(
                "{} {}",
                t("No GitLab merge request found for commit", "未找到该提交关联的合并请求："),
                &sha[..sha.len().min(8)]
            );
            host::notify(NotificationLevel::Info, "GitLab", &msg);
            return Ok(Some(msg));
        }
        let iid = if mrs.len() == 1 {
            mrs[0].iid
        } else {
            let items: Vec<_> = mrs
                .iter()
                .map(|m| PickItem::new(&m.iid.to_string(), &format!("!{} {}", m.iid, m.title)))
                .collect();
            let Some(chosen) = host::pick(
                t("Merge requests containing this line", "包含此代码行的合并请求"),
                &items,
            )? else {
                return Ok(None);
            };
            chosen
                .parse::<u64>()
                .map_err(|_| Error::from("Invalid merge request selection"))?
        };
        self.open_mr_detail_tab(ctx, iid)?;
        Ok(Some(format!("!{iid}")))
    }

    fn view_pipeline_test_report(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let pipeline_id = match arg.and_then(|s| s.strip_prefix("pipe:").unwrap_or(s).parse::<u64>().ok()) {
            Some(id) => id,
            None => {
                let pipes =
                    api::pipelines(&work.server, meta.id, work.branch.as_deref()).map_err(Error::from)?;
                pipes
                    .first()
                    .map(|p| p.id)
                    .ok_or_else(|| Error::from(t("No pipeline found.", "未找到流水线。")))?
            }
        };
        let report = api::pipeline_test_report(&work.server, meta.id, pipeline_id).map_err(Error::from)?;
        if report.failures.is_empty() {
            let msg = format!(
                "Pipeline #{pipeline_id}: {} passed, {} failed, {} skipped (total {})",
                report.success_count, report.failed_count, report.skipped_count, report.total_count
            );
            host::notify(NotificationLevel::Info, "GitLab", &msg);
            return Ok(Some(msg));
        }
        let mut md = format!(
            "# Pipeline #{pipeline_id} Test Report\n\n\
             - Total: **{}** | Passed: **{}** | Failed: **{}** | Errors: **{}** | Skipped: **{}**\n\n\
             ## Failed Test Cases\n\n",
            report.total_count,
            report.success_count,
            report.failed_count,
            report.error_count,
            report.skipped_count
        );
        for fail in &report.failures {
            md.push_str(&format!("### {} — `{}`\n", fail.suite, fail.name));
            if !fail.classname.is_empty() || !fail.file.is_empty() {
                md.push_str(&format!("- Location: `{}` `{}`\n", fail.classname, fail.file));
            }
            if !fail.system_output.is_empty() {
                md.push_str(&format!(
                    "\n```text\n{}\n```\n\n",
                    api::strip_ansi(&fail.system_output)
                ));
            }
        }
        let _ = host::open_content_tab(&ContentTab {
            key: format!("gitlab-test-report-{pipeline_id}"),
            title: format!("Test Report #{pipeline_id}"),
            file_name: Some(format!("test-report-{pipeline_id}.md")),
            language: Some("markdown".into()),
            content: md,
            read_only: true,
            actions: Vec::new(),
        });
        Ok(Some(format!("{} failures", report.failures.len())))
    }

    fn manage_ci_variables(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let vars = api::ci_variables(&work.server, meta.id).map_err(Error::from)?;
        let mut items = vec![PickItem::new(
            "__add__",
            t("+ Add new CI/CD variable…", "+ 新增 CI/CD 变量…"),
        )];
        for v in &vars {
            let mut flags = vec![format!("env:{}", v.environment_scope)];
            if v.protected {
                flags.push("protected".into());
            }
            if v.masked {
                flags.push("masked".into());
            }
            items.push(PickItem::new(&v.key, &v.key).description(&flags.join(" · ")));
        }
        let Some(choice) = host::pick(t("GitLab CI/CD Variables", "GitLab CI/CD 变量"), &items)? else {
            return Ok(None);
        };
        let (key, exists, default_env, default_protected, default_masked) = if choice == "__add__" {
            let Some(k) = host::input(t("Variable key (e.g. API_URL)", "变量名（如 API_URL）"), None)?
                .filter(|s| !s.trim().is_empty())
            else {
                return Ok(None);
            };
            (k.trim().to_owned(), false, "*".to_owned(), false, true)
        } else {
            let existing = vars.iter().find(|v| v.key == choice);
            (
                choice,
                true,
                existing.map(|v| v.environment_scope.clone()).unwrap_or_else(|| "*".into()),
                existing.is_some_and(|v| v.protected),
                existing.is_some_and(|v| v.masked),
            )
        };
        let Some(val) = host::input(
            &format!("{} {key}", t("New value for", "输入变量新值：")),
            None,
        )?
        .filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let env_scope = host::input(
            t("Environment scope (default *)", "环境范围（默认 *）"),
            Some(&default_env),
        )?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "*".into());
        api::upsert_ci_variable(
            &work.server,
            meta.id,
            &key,
            &val,
            &env_scope,
            default_protected,
            default_masked,
            exists,
        )
        .map_err(Error::from)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} {key} ({env_scope})", t("Saved CI/CD variable", "已保存 CI/CD 变量")),
        );
        Ok(Some(key))
    }

    fn show_protected_branches(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let branches = api::protected_branches(&work.server, meta.id).map_err(Error::from)?;
        if branches.is_empty() {
            let msg = t("No protected branches configured.", "未配置分支保护规则。");
            host::notify(NotificationLevel::Info, "GitLab", msg);
            return Ok(Some(msg.into()));
        }
        let items: Vec<_> = branches
            .iter()
            .map(|b| {
                let mut desc = format!("Push: {} · Merge: {}", b.push_access, b.merge_access);
                if b.allow_force_push {
                    desc.push_str(" · Force push allowed");
                }
                if b.code_owner_approval_required {
                    desc.push_str(" · CODEOWNERS required");
                }
                PickItem::new(&b.name, &b.name).description(&desc)
            })
            .collect();
        let _ = host::pick(t("Protected Branches", "受保护分支规则"), &items)?;
        Ok(Some(format!("{} protected branches", branches.len())))
    }

    fn create_mr_from_issue(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let iid = match arg.and_then(|s| s.strip_prefix("issue:").unwrap_or(s).parse::<u64>().ok()) {
            Some(id) => id,
            None => {
                let issues = api::issues(&work.server, meta.id, "opened", None).map_err(Error::from)?;
                if issues.is_empty() {
                    return Err(t("No open issues found.", "没有打开的议题。").into());
                }
                let items: Vec<_> = issues
                    .iter()
                    .map(|i| PickItem::new(&i.iid.to_string(), &format!("#{} {}", i.iid, i.title)))
                    .collect();
                let Some(chosen) = host::pick(
                    t("Select issue to create branch & Draft MR", "选择要创建分支与草稿 MR 的议题"),
                    &items,
                )? else {
                    return Ok(None);
                };
                chosen
                    .parse::<u64>()
                    .map_err(|_| Error::from("Invalid issue selection"))?
            }
        };
        let issue = api::issue(&work.server, meta.id, iid).map_err(Error::from)?;
        let slug: String = issue
            .title
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .chars()
            .take(40)
            .collect();
        let default_branch_name = if slug.is_empty() {
            format!("issue-{iid}")
        } else {
            format!("{iid}-{slug}")
        };
        let Some(branch_name) = host::input(
            t("New branch name", "新分支名称"),
            Some(&default_branch_name),
        )?
        .map(|s| s.trim().to_owned())
        .filter(|s| git::safe_ref(s)) else {
            return Ok(None);
        };
        api::create_branch(&work.server, meta.id, &branch_name, &meta.default_branch)
            .map_err(Error::from)?;
        let mr_title = format!("Draft: Resolve \"{}\"", issue.title);
        let mr_desc = format!("Closes #{iid}");
        let mr = api::create_merge_request(
            &work.server,
            meta.id,
            &api::CreateMrOptions {
                source: &branch_name,
                target: &meta.default_branch,
                title: &mr_title,
                description: &mr_desc,
                draft: true,
                remove_source_branch: true,
                squash: false,
                assignee_ids: Vec::new(),
                reviewer_ids: Vec::new(),
                labels: issue.labels.clone(),
            },
        )
        .map_err(Error::from)?;
        let _ = git(ctx, &["fetch".into(), work.remote.clone(), branch_name.clone()]);
        let _ = git(ctx, &["checkout".into(), branch_name.clone()]);
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!(
                "{} !{} ({branch_name})",
                t("Created Draft MR from issue", "已从议题创建草稿 MR"),
                mr.iid
            ),
        );
        host::refresh_view(MR_VIEW);
        self.open_mr_detail_tab(ctx, mr.iid)?;
        Ok(Some(format!("!{}", mr.iid)))
    }

    fn browse_wiki(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = self.get_meta(&work)?;
        let pages = api::wiki_pages(&work.server, meta.id).map_err(Error::from)?;
        if pages.is_empty() {
            let msg = t("No Wiki pages found in this project.", "该项目暂无 Wiki 页面。");
            host::notify(NotificationLevel::Info, "GitLab", msg);
            return Ok(Some(msg.into()));
        }
        let items: Vec<_> = pages
            .iter()
            .map(|p| PickItem::new(&p.slug, &p.title).description(&p.slug))
            .collect();
        let Some(slug) = host::pick(t("GitLab Project Wiki", "GitLab 项目 Wiki"), &items)? else {
            return Ok(None);
        };
        let page = api::wiki_page(&work.server, meta.id, &slug).map_err(Error::from)?;
        let _ = host::open_content_tab(&ContentTab {
            key: format!("gitlab-wiki-{}", page.slug),
            title: format!("Wiki: {}", page.title),
            file_name: Some(format!("{}.md", page.slug)),
            language: Some("markdown".into()),
            content: page.content,
            read_only: true,
            actions: Vec::new(),
        });
        Ok(Some(page.slug))
    }

    fn refresh_status(&mut self, ctx: &Invocation) {
        let Ok(work) = work(ctx) else {
            let _ = host::set_context("isGitLabRepo", ContextValue::Flag(false));
            self.maybe_prompt_detected_remote(ctx);
            return;
        };
        let _ = host::set_context("isGitLabRepo", ContextValue::Flag(true));
        let (item, menu) = self.build_status_and_menu(&work);
        if host::set_window_status_item_menu(STATUS_ID, &item, &menu).is_err() {
            let _ = host::set_window_status_item(STATUS_ID, &item);
        }
    }

    fn build_status_and_menu(&mut self, work: &Work) -> (StatusItem, Vec<StatusMenuEntry>) {
        let mut menu = Vec::new();
        let mut item = StatusItem {
            text: "GitLab".into(),
            tooltip: Some(
                t(
                    "No open merge request for this branch.",
                    "当前分支没有打开的合并请求。",
                )
                .into(),
            ),
            command: Some("show-merge-requests".into()),
        };
        if work.server.token_ready()
            && let Some(branch) = work.branch.as_deref()
            && let Ok(meta) = self.get_meta(work)
            && let Ok(mrs) =
                api::merge_requests(&work.server, meta.id, "opened", None, Some(branch))
            && let Some(mr) = mrs.first()
        {
            item = StatusItem {
                text: format!("MR !{}", mr.iid),
                tooltip: Some(mr.title.clone()),
                command: Some("show-merge-requests".into()),
            };
            menu.push(StatusMenuEntry::Header(format!("!{} {}", mr.iid, mr.title)));
            menu.push(StatusMenuEntry::Action {
                label: t("Open Merge Request Detail", "打开合并请求详情").into(),
                description: Some(format!("{} → {}", mr.source, mr.target)),
                command: "open-merge-request-detail".into(),
                argument: Some(mr.iid.to_string()),
            });
            menu.push(StatusMenuEntry::Action {
                label: t("Review Changes", "审查变更").into(),
                description: None,
                command: "review-merge-request".into(),
                argument: Some(mr.iid.to_string()),
            });
            menu.push(StatusMenuEntry::Separator);
        }
        menu.push(StatusMenuEntry::Action {
            label: t("Create Merge Request", "创建合并请求").into(),
            description: None,
            command: "create-merge-request".into(),
            argument: None,
        });
        menu.push(StatusMenuEntry::Action {
            label: t("Show Merge Requests", "显示合并请求").into(),
            description: None,
            command: "show-merge-requests".into(),
            argument: None,
        });
        menu.push(StatusMenuEntry::Action {
            label: t("Show Pipelines", "显示流水线").into(),
            description: None,
            command: "show-pipelines".into(),
            argument: None,
        });
        menu.push(StatusMenuEntry::Action {
            label: t("Copy Link to Current File", "复制当前文件链接").into(),
            description: None,
            command: "copy-link".into(),
            argument: None,
        });
        menu.push(StatusMenuEntry::Separator);
        menu.push(StatusMenuEntry::Action {
            label: t("Manage GitLab Accounts…", "管理 GitLab 账号…").into(),
            description: Some(work.server.remote.host.clone()),
            command: "manage-accounts".into(),
            argument: None,
        });
        (item, menu)
    }
}

struct Work {
    server: ResolvedServer,
    remote: String,
    branch: Option<String>,
    commit: Option<String>,
    file: Option<FocusedFile>,
}

struct FocusedFile {
    relative: String,
    directory: bool,
    start: Option<u32>,
    end: Option<u32>,
}

fn require_work(ctx: &Invocation) -> Result<Result<Work, String>, Error> {
    match work(ctx) {
        Ok(work) => Ok(Ok(work)),
        Err(Error::Failed(message)) => Ok(Err(message)),
        Err(error) => Err(error),
    }
}

fn work(ctx: &Invocation) -> Result<Work, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
    let focus = focus_path(ctx);
    let located = focus
        .as_deref()
        .and_then(|path| project.vcs_repository_at(path).ok().flatten());
    let (remotes, branch, commit, relative) = if let Some(info) = located {
        let openidea_plugin::RepositoryInfo {
            remotes,
            branch,
            commit,
            relative_path,
            ..
        } = info;
        let relative = clean_relative(&relative_path);
        let remotes = if remotes.is_empty() {
            project.vcs_remotes().map_err(explain_and_guide)?
        } else {
            remotes
        };
        (remotes, branch, commit, relative)
    } else {
        let status = project
            .vcs_status()
            .map_err(explain_and_guide)?
            .unwrap_or_default();
        let root = if status.root.is_empty() {
            project.root().unwrap_or_default()
        } else {
            status.root.clone()
        };
        let relative = focus
            .as_deref()
            .and_then(|path| strip_root(&root, path))
            .and_then(|path| clean_relative(&path));
        (
            project.vcs_remotes().map_err(explain_and_guide)?,
            status.branch,
            status.commit,
            relative,
        )
    };
    let preferred_remote = project
        .root()
        .ok()
        .and_then(|root| host::storage::get(&remote_pref_key(&root)).ok().flatten());
    let (remote, resolved) =
        match accounts::match_any_remote_preferring(&remotes, preferred_remote.as_deref()) {
        Ok(matched) => matched,
        Err(code) if code == "UNSAFE_REMOTE" => {
            return Err(t(
                "The GitLab remote has a name git cannot be given as one argument. Rename it, then try again.",
                "GitLab 远程的名字不能作为 git 的一个参数。请先重命名再试。",
            )
            .into());
        }
        Err(code) => {
            let web = code.strip_prefix("NO_REMOTE:").unwrap_or("https://gitlab.com");
            return Err(no_remote(web).into());
        }
    };
    let file = relative.and_then(|relative| {
        let path = focus.as_deref()?;
        let directory = project
            .stat(path)
            .is_ok_and(|stat| stat.kind == FileKind::Directory);
        let (start, end) = if directory {
            (None, None)
        } else {
            lines_for(ctx, path)
        };
        Some(FocusedFile {
            relative,
            directory,
            start,
            end,
        })
    });
    Ok(Work {
        server: resolved,
        remote,
        branch,
        commit,
        file,
    })
}

fn pick_users_search(
    server: &ResolvedServer,
    project_id: u64,
    title: &str,
) -> Result<Vec<u64>, Error> {
    let (initial, _) = api::search_members(server, project_id, "", 1).unwrap_or_default();
    let initial_items: Vec<_> = initial
        .iter()
        .map(|u| PickItem::new(&u.id.to_string(), &u.name).description(&format!("@{}", u.username)))
        .collect();
    let server_clone = server.clone();
    let chosen = host::pick_search(title, &initial_items, true, |query, cursor| {
        let page: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
        let (users, next) =
            api::search_members(&server_clone, project_id, query, page).map_err(Error::from)?;
        Ok(PickPage {
            items: users
                .iter()
                .map(|u| {
                    PickItem::new(&u.id.to_string(), &u.name)
                        .description(&format!("@{}", u.username))
                })
                .collect(),
            next,
        })
    })?;
    Ok(chosen
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| id.parse::<u64>().ok())
        .collect())
}

fn pick_labels_search(server: &ResolvedServer, project_id: u64) -> Result<Vec<String>, Error> {
    let (initial, _) = api::search_labels(server, project_id, "", 1).unwrap_or_default();
    let initial_items: Vec<_> = initial
        .iter()
        .map(|l| PickItem::new(&l.name, &l.name).description(&l.description))
        .collect();
    let server_clone = server.clone();
    let chosen = host::pick_search(
        t("Select labels", "选择标签"),
        &initial_items,
        true,
        |query, cursor| {
            let page: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
            let (labels, next) =
                api::search_labels(&server_clone, project_id, query, page).map_err(Error::from)?;
            Ok(PickPage {
                items: labels
                    .iter()
                    .map(|l| PickItem::new(&l.name, &l.name).description(&l.description))
                    .collect(),
                next,
            })
        },
    )?;
    Ok(chosen.unwrap_or_default())
}

fn parse_detail_tab_key(key: &str) -> Option<(&str, u64)> {
    let mut parts = key.split(':');
    let kind = parts.next()?;
    let _project_id = parts.next()?;
    let iid = parts.next()?.parse::<u64>().ok()?;
    Some((kind, iid))
}

fn no_remote(web: &str) -> String {
    if zh() {
        format!(
            "这个项目在 {web} 上没有 Git 远程。私有 GitLab 请在「设置 › 插件 › GitLab」填写服务器地址或添加多账号。"
        )
    } else {
        format!(
            "This project has no Git remote on {web}. For a private GitLab, set its URL in Settings › Plugins › GitLab or add an account."
        )
    }
}

fn focus_path(ctx: &Invocation) -> Option<String> {
    ctx.selected_paths()
        .into_iter()
        .find(|path| !path.is_empty())
        .or_else(|| ctx.editor().map(|editor| editor.path()))
}

fn lines_for(ctx: &Invocation, path: &str) -> (Option<u32>, Option<u32>) {
    let Some(editor) = ctx.editor() else {
        return (None, None);
    };
    if editor.path() != path {
        return (None, None);
    }
    editor
        .selections()
        .ok()
        .map(|ranges| line_span(&ranges))
        .unwrap_or((None, None))
}

fn line_span(ranges: &[Range]) -> (Option<u32>, Option<u32>) {
    let mut start = u32::MAX;
    let mut end = 0u32;
    for range in ranges {
        let (from, to) = if range.is_empty() {
            (range.start.line, range.start.line)
        } else {
            let last = if range.end.character == 0 && range.end.line > range.start.line {
                range.end.line - 1
            } else {
                range.end.line
            };
            (range.start.line, last)
        };
        start = start.min(from);
        end = end.max(to);
    }
    if start == u32::MAX {
        (None, None)
    } else {
        (Some(start + 1), Some(end + 1))
    }
}

fn strip_root(root: &str, path: &str) -> Option<String> {
    let root = root.trim_end_matches(['/', '\\']).replace('\\', "/");
    if root.is_empty() {
        return None;
    }
    let path = path.replace('\\', "/");
    let rest = path.strip_prefix(&root)?.trim_start_matches('/');
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_owned())
    }
}

fn clean_relative(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let path = path.trim_matches('/');
    if path.is_empty()
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        None
    } else {
        Some(path.to_owned())
    }
}

fn selected_text(ctx: &Invocation) -> Result<(String, String), Error> {
    let editor = ctx
        .editor()
        .ok_or_else(|| Error::from(t("Focus an editor first.", "请先聚焦一个编辑器。")))?;
    let name = file_name(&editor.path());
    let document = editor.document().map_err(explain_and_guide)?;
    let selections = editor.selections().map_err(explain_and_guide)?;
    let mut chunks = Vec::new();
    for range in &selections {
        if range.is_empty() {
            continue;
        }
        if let Some(text) = document.text_in(*range)
            && !text.is_empty()
        {
            chunks.push(text.to_owned());
        }
    }
    if chunks.is_empty()
        && let Some(range) = selections.first()
    {
        chunks.push(line_at(&document.text, range.start.line));
    }
    Ok((name, chunks.join("\n")))
}

fn line_at(text: &str, line: u32) -> String {
    text.split_inclusive('\n')
        .nth(line as usize)
        .unwrap_or("")
        .trim_end_matches(['\n', '\r'])
        .to_owned()
}

fn file_name(path: &str) -> String {
    match path.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() && name != "." && name != ".." => name.to_owned(),
        _ => "snippet.txt".into(),
    }
}

fn git(ctx: &Invocation, args: &[String]) -> Result<(), Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
    let output = project
        .run_process("git", args, None)
        .map_err(explain_and_guide)?;
    if output.status == Some(0) {
        return Ok(());
    }
    let detail = if output.stderr.trim().is_empty() {
        output.stdout.trim()
    } else {
        output.stderr.trim()
    };
    Err(if detail.is_empty() {
        Error::from(t("git failed.", "git 执行失败。"))
    } else {
        Error::Failed(detail.to_owned())
    })
}

fn usable_clone_url(url: &str, host: &str) -> bool {
    let Some(parsed) = git::parse_remote(url) else {
        return false;
    };
    git::same_host(host, &parsed.host)
        && !parsed.project.is_empty()
        && !url.contains('@')
        && !url.contains(char::is_whitespace)
        && !url.starts_with('-')
        && (url.starts_with("https://") || url.starts_with("http://"))
}

fn valid_project_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

fn plain(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
}

fn notify_missing_token() {
    let _ = host::notify_with_actions(
        NotificationLevel::Warning,
        "GitLab",
        t(
            "Add a GitLab personal access token to use this action.",
            "请先配置 GitLab 个人访问令牌。",
        ),
        &[
            NotificationAction::new(t("Open Settings", "打开设置"), "open-settings"),
            NotificationAction::new(t("Create Token", "创建令牌"), "create-token"),
        ],
    );
}

fn explain_and_guide(error: Error) -> Error {
    match error {
        Error::Denied(cap) if cap.starts_with("net") => {
            let msg = if zh() {
                format!("尚未允许访问 {cap}。请在「设置 › 插件 › GitLab」批准这台服务器。")
            } else {
                format!("{cap} is not granted. Approve this GitLab server in Settings › Plugins › GitLab.")
            };
            let _ = host::notify_with_actions(
                NotificationLevel::Warning,
                "GitLab",
                &msg,
                &[NotificationAction::new(
                    t("Open Permissions", "打开权限设置"),
                    "open-permissions",
                )],
            );
            Error::Failed(msg)
        }
        Error::Denied(cap) if cap.starts_with("process:") => {
            let msg = t(
                "Allow the plugin to run git in Settings › Plugins › GitLab.",
                "请在「设置 › 插件 › GitLab」允许插件运行 git。",
            );
            let _ = host::notify_with_actions(
                NotificationLevel::Warning,
                "GitLab",
                msg,
                &[NotificationAction::new(
                    t("Open Permissions", "打开权限设置"),
                    "open-permissions",
                )],
            );
            Error::from(msg)
        }
        Error::Denied(cap) if cap.starts_with("fs.read:") => {
            let msg = if zh() {
                format!("尚未允许读取 {cap}。请在「设置 › 插件 › GitLab」授予读取权限后再导入。")
            } else {
                format!("{cap} is not granted. Allow reading that path in Settings › Plugins › GitLab.")
            };
            let _ = host::notify_with_actions(
                NotificationLevel::Warning,
                "GitLab",
                &msg,
                &[NotificationAction::new(
                    t("Open Permissions", "打开权限设置"),
                    "open-permissions",
                )],
            );
            Error::Failed(msg)
        }
        Error::Denied(cap) if cap == "clipboard" => {
            let msg = t(
                "Allow clipboard access in Settings › Plugins › GitLab.",
                "请在「设置 › 插件 › GitLab」允许访问剪贴板。",
            );
            let _ = host::notify_with_actions(
                NotificationLevel::Warning,
                "GitLab",
                msg,
                &[NotificationAction::new(
                    t("Open Permissions", "打开权限设置"),
                    "open-permissions",
                )],
            );
            Error::from(msg)
        }
        other => other,
    }
}

fn pipeline_icon(status: &str) -> &'static str {
    match status {
        "success" => "check",
        "failed" | "canceled" => "error",
        "running" | "pending" => "run",
        _ => "clock",
    }
}

fn mr_buttons() -> Vec<Button> {
    vec![
        Button::new("refresh", t("Refresh", "刷新")).icon("refresh"),
        Button::new("create", t("New merge request", "新建合并请求")).icon("add"),
        Button::new("review", t("Review changes", "审查变更")).icon("diff"),
        Button::new("checkout", t("Check out", "检出")).icon("branch"),
        Button::new("approve", t("Approve", "批准")),
        Button::new("merge", t("Merge", "合并")),
        Button::new("filter", t("Filter", "筛选")).icon("filter"),
    ]
}

fn pipeline_buttons(branch_only: bool) -> Vec<Button> {
    vec![
        Button::new("refresh", t("Refresh", "刷新")).icon("refresh"),
        Button::new("run", t("Run pipeline", "运行流水线")).icon("run"),
        Button::new(
            "branch-filter",
            if branch_only {
                t("All branches", "全部分支")
            } else {
                t("Current branch", "当前分支")
            },
        )
        .icon("filter"),
    ]
}

fn issue_buttons() -> Vec<Button> {
    vec![
        Button::new("refresh", t("Refresh", "刷新")).icon("refresh"),
        Button::new("create", t("New issue", "新建议题")).icon("add"),
        Button::new("filter", t("Filter", "筛选")).icon("filter"),
    ]
}

fn todo_buttons() -> Vec<Button> {
    vec![
        Button::new("refresh", t("Refresh", "刷新")).icon("refresh"),
        Button::new("done", t("Mark done", "标记已读")).icon("check"),
        Button::new("done-all", t("Mark all done", "全部已读")),
    ]
}

fn remote_pref_key(project_root: &str) -> String {
    format!("remote:{project_root}")
}

/// Loads MRs from local `storage` cache and refreshes incrementally using `updated_after`.
fn load_merge_requests_incremental(
    server: &ResolvedServer,
    project_id: u64,
    state: &str,
    scope: &str,
) -> Result<Vec<api::MergeRequest>, String> {
    let cache_key = format!("mr-cache:{project_id}:{state}:{scope}");
    let cached: Vec<api::MergeRequest> = host::storage::get(&cache_key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let latest_updated = cached
        .iter()
        .map(|m| m.updated_at.as_str())
        .filter(|s| !s.is_empty())
        .max()
        .map(str::to_owned);
    let query_state = if latest_updated.is_some() && !cached.is_empty() {
        "all"
    } else {
        state
    };
    let fresh = api::merge_requests_since(
        server,
        project_id,
        query_state,
        Some(scope),
        None,
        latest_updated.as_deref(),
    )?;
    let merged = if latest_updated.is_some() && !cached.is_empty() {
        let mut by_iid: HashMap<u64, api::MergeRequest> =
            cached.into_iter().map(|m| (m.iid, m)).collect();
        for mr in fresh {
            if state == "all" || mr.state == state {
                by_iid.insert(mr.iid, mr);
            } else {
                by_iid.remove(&mr.iid);
            }
        }
        let mut list: Vec<_> = by_iid.into_values().collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.iid.cmp(&a.iid)));
        list
    } else {
        fresh
    };
    if let Ok(raw) = serde_json::to_string(&merged) {
        let _ = host::storage::set(&cache_key, &raw);
    }
    Ok(merged)
}

fn base64url_nopad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

fn pkce_s256_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_nopad(&digest)
}

fn generate_oauth_pkce_and_state() -> Result<(String, String, String), Error> {
    let mut verifier_bytes = [0u8; 32];
    let mut state_bytes = [0u8; 32];
    getrandom::fill(&mut verifier_bytes)
        .map_err(|e| Error::from(format!("Failed to generate random PKCE verifier: {e}")))?;
    getrandom::fill(&mut state_bytes)
        .map_err(|e| Error::from(format!("Failed to generate random OAuth state: {e}")))?;
    let verifier = base64url_nopad(&verifier_bytes);
    let challenge = pkce_s256_challenge(&verifier);
    let state = base64url_nopad(&state_bytes);
    Ok((verifier, challenge, state))
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn validate_oauth_callback(callback_query: &str, expected_state: &str) -> Result<String, Error> {
    if expected_state.is_empty() {
        return Err(Error::from(t(
            "Invalid OAuth login state.",
            "无效的 OAuth 登录状态。",
        )));
    }
    let Some(returned_state) = extract_query_param(callback_query, "state") else {
        return Err(Error::from(t(
            "OAuth callback was missing the required state parameter.",
            "OAuth 回调缺少必需的 state 参数，已拒绝此次登录。",
        )));
    };
    if !ct_eq(returned_state.as_bytes(), expected_state.as_bytes()) {
        return Err(Error::from(t(
            "OAuth callback state did not match this login attempt.",
            "OAuth 回调的 state 与本次登录不匹配，已拒绝此次登录。",
        )));
    }
    if let Some(err) = extract_query_param(callback_query, "error") {
        return Err(Error::from(format!(
            "{}: {err}",
            t("OAuth login failed", "OAuth 登录失败")
        )));
    }
    extract_query_param(callback_query, "code").ok_or_else(|| {
        Error::from(t(
            "OAuth callback did not contain a code.",
            "OAuth 回调未包含授权码。",
        ))
    })
}

fn extract_query_param(raw: &str, name: &str) -> Option<String> {
    let raw = raw.split('#').next().unwrap_or(raw);
    let query = raw.split_once('?').map(|(_, q)| q).unwrap_or(raw);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == name
            && !v.is_empty()
        {
            return Some(v.to_owned());
        }
    }
    None
}

fn with_settings_button(mut buttons: Vec<Button>) -> Vec<Button> {
    buttons.push(Button::new("settings", t("Settings", "设置")).icon("settings"));
    buttons
}

fn with_buttons(mut view: View, buttons: Vec<Button>) -> View {
    for button in buttons {
        view = view.button(button);
    }
    view
}

fn show(text: &str, buttons: Vec<Button>, status: Option<&str>) -> View {
    let view = with_buttons(View::message(text), buttons);
    match status {
        Some(status) => view.status(status),
        None => view,
    }
}

fn clone_labels() -> Value {
    json!({
        "search": t("Search repositories", "搜索仓库"),
        "refresh": t("Refresh", "刷新"),
        "loading": t("Loading…", "正在加载…"),
        "empty": t("This token can see no project.", "这个令牌看不到任何项目。"),
        "noMatch": t("No project matches.", "没有匹配的项目。"),
        "private": t("private", "私有"),
        "internal": t("internal", "内部"),
        "hint": t("Click a project to fill in its clone URL. Double-click to clone it.", "单击项目填入克隆地址，双击直接克隆。"),
        "truncated": t("The list stopped after 500 projects. There may be more.", "列表在 500 个项目后停止，可能还有更多。"),
        "failed": t("Could not load projects.", "无法加载项目。"),
    })
}

fn detail_labels() -> Value {
    json!({
        "loading": t("Loading…", "正在加载…"),
        "draft": t("Draft", "草稿"),
        "conflicts": t("Conflicts", "存在冲突"),
        "by": t("by", "作者"),
        "assignees": t("Assignees", "指派人"),
        "reviewers": t("Reviewers", "审查人"),
        "reviewChanges": t("Review Changes", "审查变更"),
        "checkout": t("Check Out", "检出"),
        "worktree": t("Open in Worktree", "在 Worktree 中打开"),
        "resolveConflicts": t("Resolve Conflicts Locally", "在本地解决冲突"),
        "editMetadata": t("Edit Metadata…", "编辑元数据…"),
        "approve": t("Approve", "批准"),
        "unapprove": t("Unapprove", "取消批准"),
        "merge": t("Merge…", "合并…"),
        "rebase": t("Rebase", "变基 (Rebase)"),
        "commits": t("Commits", "提交列表"),
        "all": t("All", "全部"),
        "unresolved": t("Unresolved", "未解决"),
        "hide": t("Hide", "折叠"),
        "show": t("Show resolved", "展开已解决"),
        "applySuggestion": t("Apply Locally", "在本地应用建议"),
        "edit": t("Edit", "编辑"),
        "delete": t("Delete", "删除"),
        "addToReview": t("Add to pending review (draft)", "加入待提交审查（草稿）"),
        "pendingReview": t("Pending review", "待提交审查评论"),
        "submitReview": t("Submit Review", "提交审查"),
        "discardReview": t("Discard", "丢弃"),
        "markReady": t("Mark Ready", "标记可合并"),
        "markDraft": t("Mark Draft", "标记草稿"),
        "close": t("Close", "关闭"),
        "reopen": t("Reopen", "重新打开"),
        "refresh": t("Refresh", "刷新"),
        "openBrowser": t("Open in Browser", "在浏览器打开"),
        "description": t("Description", "描述"),
        "noDescription": t("No description.", "无描述。"),
        "discussions": t("Discussions", "讨论"),
        "noDiscussions": t("No comments yet.", "暂无评论。"),
        "comment": t("Comment", "评论"),
        "resolve": t("Resolve", "标记已解决"),
        "unresolve": t("Unresolve", "取消解决"),
        "reply": t("Reply", "回复"),
        "replyPlaceholder": t("Write a reply…", "输入回复…"),
        "commentPlaceholder": t("Add a comment…", "添加评论…"),
        "addComment": t("Comment", "发表评论"),
    })
}

fn zh() -> bool {
    host::locale().to_ascii_lowercase().starts_with("zh")
}

fn t<'a>(en: &'a str, zh_text: &'a str) -> &'a str {
    if zh() { zh_text } else { en }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::{
        DiffReviewAction, GitActionBranch, GitActionCommit, GitActionContext, HttpRequest,
        HttpResponse, Position, RepositoryStatus,
    };

    fn host() -> MockHost {
        let host = MockHost::install().with_capabilities(&[
            "secrets",
            "storage",
            "vcs.read",
            "project.read",
            "editor.read",
            "clipboard",
            "events",
            "process:git",
            "net:gitlab.com",
            "net:gitlab.example.com",
            "net:git.corp.local",
        ]);
        host.set_secret("token", "test-token");
        accounts::bind_legacy_token_origin("https://gitlab.com").unwrap();
        host
    }

    fn respond(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn token_header(request: &HttpRequest) -> Option<&str> {
        request
            .headers
            .iter()
            .find(|(name, _)| name == "PRIVATE-TOKEN")
            .map(|(_, value)| value.as_str())
    }

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    fn gitlab_remote(host: &MockHost) {
        host.set_vcs_remotes(&[("origin", "https://gitlab.com/acme/app.git")]);
        host.set_vcs_status(Some(RepositoryStatus {
            root: "/project".into(),
            branch: Some("feature".into()),
            commit: Some("abc123def456".into()),
            ..RepositoryStatus::default()
        }));
    }

    #[test]
    fn line_span_is_one_based_and_half_open() {
        let caret = Range::new(Position::new(4, 2), Position::new(4, 2));
        assert_eq!(line_span(&[caret]), (Some(5), Some(5)));
        let lines = Range::new(Position::new(0, 0), Position::new(2, 0));
        assert_eq!(line_span(&[lines]), (Some(1), Some(2)));
        assert_eq!(line_span(&[]), (None, None));
    }

    #[test]
    fn the_clone_page_lists_a_private_gitlab() {
        let host = host();
        host.set_setting("server", "\"https://gitlab.example.com\"");
        accounts::bind_legacy_token_origin("https://gitlab.example.com").unwrap();
        host.on_fetch(|request| {
            assert_eq!(token_header(request), Some("test-token"));
            assert!(
                request
                    .url
                    .starts_with("https://gitlab.example.com/api/v4/projects?"),
                "{}",
                request.url
            );
            Ok(respond(
                200,
                r#"[{"path_with_namespace":"acme/app","description":"Payments","visibility":"private","http_url_to_repo":"https://gitlab.example.com/acme/app.git","ssh_url_to_repo":"git@gitlab.example.com:acme/app.git"}]"#,
            ))
        });
        let mut plugin = Gitlab::default();
        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"list"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let (_, text) = host.view_messages().pop().unwrap();
        let message: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(message["op"], "repos");
        assert_eq!(message["repos"][0]["name"], "acme/app");
        assert_eq!(message["truncated"], false);

        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"list"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 1, "a second list uses the cache");
        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"refresh"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 2);
    }

    #[test]
    fn the_clone_page_asks_for_a_token_without_calling_gitlab() {
        let host = MockHost::install().with_capabilities(&["secrets", "storage", "net:gitlab.com"]);
        let mut plugin = Gitlab::default();
        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"list"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let (_, text) = host.view_messages().pop().unwrap();
        let message: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(message["op"], "error");
        assert!(message["message"].as_str().unwrap().contains("token"));
        assert!(host.requests().is_empty());
    }

    #[test]
    fn multi_instance_accounts_match_by_remote_host() {
        let host = host();
        host.set_secret("accounts/git-corp-local", "");
        let acc = accounts::add_account("https://git.corp.local", Some("Corp"), "corp-secret")
            .unwrap();
        assert_eq!(acc.secret_name(), "accounts/git-corp-local");
        host.set_vcs_remotes(&[("origin", "git@git.corp.local:team/service.git")]);
        host.set_vcs_status(Some(RepositoryStatus {
            root: "/project".into(),
            branch: Some("main".into()),
            commit: Some("deadbeef".into()),
            ..RepositoryStatus::default()
        }));
        host.on_fetch(|request| {
            assert_eq!(token_header(request), Some("corp-secret"));
            assert!(request.url.starts_with("https://git.corp.local/api/v4/"));
            if request.url.contains("/merge_requests") {
                Ok(respond(200, "[]"))
            } else {
                Ok(respond(
                    200,
                    r#"{"id":99,"path_with_namespace":"team/service","default_branch":"main"}"#,
                ))
            }
        });
        let mut plugin = Gitlab::default();
        let _ = plugin.render(MR_VIEW, None, &host.invocation()).unwrap();
        assert_eq!(host.requests().len(), 2);
    }

    #[test]
    fn open_on_gitlab_uses_the_commit_lines_of_the_focused_file() {
        let host = host();
        host.set_setting("server", "\"https://gitlab.example.com\"");
        host.set_vcs_remotes(&[("origin", "git@gitlab.example.com:acme/app.git")]);
        host.set_vcs_status(Some(RepositoryStatus {
            root: "/project".into(),
            branch: Some("main".into()),
            commit: Some("abc123".into()),
            ..RepositoryStatus::default()
        }));
        host.open_editor(
            "/project/src/main.rs",
            "rust",
            "fn main() {}\n",
            &[(0, 0, 2, 0)],
        );
        let mut plugin = Gitlab::default();
        plugin
            .run_command("copy-link", &host.invocation(), None)
            .unwrap();
        let url = host.clipboard().unwrap();
        assert_eq!(
            url,
            "https://gitlab.example.com/acme/app/-/blob/main/src/main.rs#L1-2"
        );
    }

    #[test]
    fn git_log_and_branch_menus_open_commit_and_branch_urls() {
        let host = host()
            .with_git_action_commits(vec![GitActionCommit {
                repository: "/project".into(),
                hash: "0123456789abcdef0123456789abcdef01234567".into(),
                subject: "Fix bug".into(),
            }])
            .with_git_action_context(GitActionContext {
                repositories: vec!["/project".into()],
                branch: Some(GitActionBranch {
                    name: "release/1.0".into(),
                    full_ref: "refs/heads/release/1.0".into(),
                    remote: false,
                }),
            });
        gitlab_remote(&host);
        let mut plugin = Gitlab::default();
        plugin
            .run_command("copy-commit-link", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.clipboard().unwrap(),
            "https://gitlab.com/acme/app/-/commit/0123456789abcdef0123456789abcdef01234567"
        );

        plugin
            .run_command("open-branch-on-gitlab", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.opened_urls(),
            ["https://gitlab.com/acme/app/-/tree/release%2F1.0"]
        );
    }

    #[test]
    fn checkout_fetches_the_merge_request_ref_and_checks_it_out() {
        let host = host();
        gitlab_remote(&host);
        host.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        let mut plugin = Gitlab {
            selected_mr: Some(7),
            ..Default::default()
        };
        plugin
            .run_command("checkout-merge-request", &host.invocation(), None)
            .unwrap();
        let runs = host.process_runs();
        assert_eq!(
            runs[0].args,
            owned(&[
                "fetch",
                "origin",
                "refs/merge-requests/7/head:refs/heads/mr-7"
            ])
        );
        assert_eq!(runs[1].args, owned(&["checkout", "mr-7"]));
    }

    #[test]
    fn an_unsafe_remote_name_never_reaches_git() {
        let host = host();
        host.set_vcs_remotes(&[("-origin", "https://gitlab.com/acme/app.git")]);
        host.set_vcs_status(Some(RepositoryStatus {
            branch: Some("feature".into()),
            ..RepositoryStatus::default()
        }));
        host.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        let mut plugin = Gitlab {
            selected_mr: Some(7),
            ..Default::default()
        };
        assert!(
            plugin
                .run_command("checkout-merge-request", &host.invocation(), None)
                .is_err()
        );
        assert!(host.process_runs().is_empty());
    }

    #[test]
    fn review_merge_request_opens_inline_review_diff_and_handles_comment() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                return Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ));
            }
            if request.url.ends_with("/merge_requests/7") {
                return Ok(respond(
                    200,
                    r#"{"iid":7,"title":"Fix","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7","diff_refs":{"base_sha":"aaa","head_sha":"bbb","start_sha":"ccc"}}"#,
                ));
            }
            if request.url.ends_with("/merge_requests/7/changes") {
                return Ok(respond(
                    200,
                    r#"{"diff_refs":{"base_sha":"aaa","head_sha":"bbb","start_sha":"ccc"},"changes":[{"old_path":"src/a.rs","new_path":"src/a.rs","new_file":false,"renamed_file":false,"deleted_file":false,"diff":""}]}"#,
                ));
            }
            if request.url.contains("/repository/files/") && request.url.contains("ref=aaa") {
                return Ok(respond(200, "fn old() {}\n"));
            }
            if request.url.contains("/repository/files/") && request.url.contains("ref=bbb") {
                return Ok(respond(200, "fn new() {}\n"));
            }
            if request.method == "POST" && request.url.ends_with("/merge_requests/7/discussions") {
                return Ok(respond(
                    201,
                    r#"{"id":"d1","individual_note":false,"notes":[{"id":1,"author":{"name":"Bob"},"body":"LGTM","created_at":"2026-01-01","system":false,"resolvable":true,"resolved":false,"position":{"old_path":"src/a.rs","new_path":"src/a.rs","new_line":1}}]}"#,
                ));
            }
            if request.url.contains("/merge_requests/7/discussions") {
                return Ok(respond(
                    200,
                    r#"[{"id":"d1","individual_note":false,"notes":[{"id":1,"author":{"name":"Bob"},"body":"LGTM","created_at":"2026-01-01","system":false,"resolvable":true,"resolved":false,"position":{"old_path":"src/a.rs","new_path":"src/a.rs","new_line":1}}]}]"#,
                ));
            }
            Ok(respond(404, "{}"))
        });

        let mut plugin = Gitlab::default();
        plugin
            .run_command("review-merge-request", &host.invocation(), Some("mr:7"))
            .unwrap();
        let opened = host.opened_review_diffs();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].2, "src/a.rs");
        assert_eq!(opened[0].3.threads.len(), 1);

        let comment_event = Event::Other {
            kind: "diff-review-action".into(),
            data: serde_json::to_string(&openidea_plugin::DiffReviewEvent {
                request_id: "req-1".into(),
                key: review::review_key(4, 7, "bbb"),
                path: "src/a.rs".into(),
                action: DiffReviewAction::Comment {
                    side: ReviewSide::Right,
                    start: 0,
                    end: 0,
                    body: "Nice".into(),
                },
            })
            .unwrap(),
        };
        plugin.handle_events(&[comment_event], &host.invocation());
        let replies = host.diff_review_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, "req-1");
        assert!(replies[0].1.is_ok());
    }

    #[test]
    fn pipelines_tree_expands_jobs_and_opens_job_log_tab() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                return Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ));
            }
            if request.url.contains("/pipelines/9/jobs") {
                return Ok(respond(
                    200,
                    r#"[{"id":42,"name":"cargo-test","stage":"test","status":"failed","web_url":"https://gitlab.com/acme/app/-/jobs/42","duration":15.0}]"#,
                ));
            }
            if request.url.contains("/pipelines?") {
                return Ok(respond(
                    200,
                    r#"[{"id":9,"status":"failed","ref":"feature","web_url":"https://gitlab.com/acme/app/-/pipelines/9"}]"#,
                ));
            }
            if request.url.contains("/jobs/42/trace") {
                return Ok(respond(200, "test result: FAILED\n"));
            }
            Ok(respond(404, "{}"))
        });

        let mut plugin = Gitlab::default();
        let view = plugin.render(PIPE_VIEW, None, &host.invocation()).unwrap();
        let Body::Tree(items) = view.body else {
            panic!("expected a tree");
        };
        assert_eq!(items[0].key, "pipe:9");

        plugin
            .handle(PIPE_VIEW, ViewEvent::Expand("pipe:9".into()), &host.invocation())
            .unwrap();
        let view = plugin.render(PIPE_VIEW, None, &host.invocation()).unwrap();
        let Body::Tree(items) = view.body else {
            panic!("expected a tree");
        };
        assert!(items.iter().any(|i| i.key == "job:42"));

        plugin
            .handle(
                PIPE_VIEW,
                ViewEvent::Activate("job:42".into()),
                &host.invocation(),
            )
            .unwrap();
        assert!(
            host.output()
                .get(OUTPUT_CHANNEL)
                .is_some_and(|s| s.contains("test result: FAILED"))
        );
    }

    #[test]
    fn share_project_creates_the_project_and_pushes_the_branch() {
        let host = host();
        host.set_vcs_status(Some(RepositoryStatus {
            branch: Some("main".into()),
            root: "/project".into(),
            ..RepositoryStatus::default()
        }));
        host.on_fetch(|request| {
            assert_eq!(request.method, "POST");
            assert!(request.url.ends_with("/api/v4/projects"));
            Ok(respond(
                201,
                r#"{"http_url_to_repo":"https://gitlab.com/acme/project.git","path_with_namespace":"acme/project"}"#,
            ))
        });
        host.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        host.answer_next_prompt(Some(&["project"]));
        host.answer_next_prompt(Some(&["private"]));
        host.answer_next_prompt(Some(&["yes"]));
        let mut plugin = Gitlab::default();
        plugin
            .run_command("share-project", &host.invocation(), None)
            .unwrap();
        let runs = host.process_runs();
        assert_eq!(
            runs[0].args,
            owned(&[
                "remote",
                "add",
                "origin",
                "https://gitlab.com/acme/project.git"
            ])
        );
        assert_eq!(
            runs[1].args,
            owned(&["push", "-u", "origin", "HEAD:refs/heads/main"])
        );
        assert_eq!(host.opened_urls(), ["https://gitlab.com/acme/project"]);
    }

    #[test]
    fn a_snippet_is_the_selection_and_opens_on_gitlab() {
        let host = host();
        gitlab_remote(&host);
        host.open_editor(
            "/project/src/main.rs",
            "rust",
            "fn main() {}\n",
            &[(0, 0, 0, 8)],
        );
        host.on_fetch(|request| {
            if request.method == "POST" {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                assert_eq!(body["files"][0]["content"], "fn main(");
                assert_eq!(body["visibility"], "private");
                return Ok(respond(
                    201,
                    r#"{"web_url":"https://gitlab.com/acme/app/-/snippets/3"}"#,
                ));
            }
            Ok(respond(
                200,
                r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
            ))
        });
        host.answer_next_prompt(Some(&["main"]));
        host.answer_next_prompt(Some(&["private"]));
        let mut plugin = Gitlab::default();
        plugin
            .run_command("create-snippet", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.opened_urls(),
            ["https://gitlab.com/acme/app/-/snippets/3"]
        );
    }

    #[test]
    fn the_status_bar_names_the_current_branch_merge_request() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.contains("/merge_requests") {
                Ok(respond(
                    200,
                    r#"[{"iid":7,"title":"Fix login","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7"}]"#,
                ))
            } else {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            }
        });
        let mut plugin = Gitlab::default();
        plugin.handle_events(&[Event::VcsChanged("/project".into())], &host.invocation());
        assert_eq!(host.status_items().get(STATUS_ID).unwrap().text, "MR !7");
    }

    #[test]
    fn views_do_not_overwrite_each_others_links() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.contains("/merge_requests") {
                Ok(respond(
                    200,
                    r#"[{"iid":7,"title":"Fix login","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7"}]"#,
                ))
            } else if request.url.contains("/issues") {
                Ok(respond(
                    200,
                    r#"[{"iid":3,"title":"Bug","web_url":"https://gitlab.com/acme/app/-/issues/3"}]"#,
                ))
            } else {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            }
        });
        let mut plugin = Gitlab::default();
        let _ = plugin.render(MR_VIEW, None, &host.invocation()).unwrap();
        let _ = plugin.render(ISSUE_VIEW, None, &host.invocation()).unwrap();
        assert_eq!(
            plugin.find_item_url("mr:7").as_deref(),
            Some("https://gitlab.com/acme/app/-/merge_requests/7")
        );
        assert_eq!(
            plugin.find_item_url("issue:3").as_deref(),
            Some("https://gitlab.com/acme/app/-/issues/3")
        );
    }

    #[test]
    fn commit_check_lints_gitlab_ci_and_reports_errors() {
        let host = host();
        gitlab_remote(&host);
        host.open_editor(
            "/project/.gitlab-ci.yml",
            "yaml",
            "broken:\n  invalid: true\n",
            &[],
        );
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            } else if request.url.ends_with("/projects/4/ci/lint") {
                Ok(respond(
                    200,
                    r#"{"valid":false,"errors":["jobs:broken config contains unknown keys: invalid"],"warnings":[]}"#,
                ))
            } else {
                Ok(respond(404, "{}"))
            }
        });
        let draft = CommitDraft {
            revision: 1,
            message: "update ci".into(),
            amend: false,
            changes: vec![openidea_plugin::CommitChange {
                repository: "/project".into(),
                path: "/project/.gitlab-ci.yml".into(),
                old_path: None,
                status: "modified".into(),
                diff: None,
                truncated: false,
            }],
        };
        let mut plugin = Gitlab::default();
        let problems = plugin
            .check("gitlab-ci-lint", &draft, &host.invocation())
            .unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].message.contains("unknown keys"));
    }

    #[test]
    fn search_provider_returns_mrs_and_issues() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            } else if request.url.contains("/merge_requests?") {
                Ok(respond(
                    200,
                    r#"[{"iid":12,"title":"Add OAuth","state":"opened","source_branch":"oauth","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/12"}]"#,
                ))
            } else if request.url.contains("/issues?") {
                Ok(respond(
                    200,
                    r#"[{"iid":5,"title":"OAuth bug","state":"opened","web_url":"https://gitlab.com/acme/app/-/issues/5"}]"#,
                ))
            } else {
                Ok(respond(404, "{}"))
            }
        });
        let mut plugin = Gitlab::default();
        let page = plugin
            .search("gitlab", "OAuth", 10, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].id, "mr:12");
        assert_eq!(page.items[1].id, "issue:5");
    }

    #[test]
    fn todos_view_lists_pending_items_and_clone_persists_protocol() {
        let host = host();
        host.on_fetch(|request| {
            if request.url.contains("/todos?") {
                Ok(respond(
                    200,
                    r#"[{"id":77,"action_name":"assigned","target_type":"MergeRequest","target":{"iid":9,"title":"Review me"},"project":{"path_with_namespace":"acme/app"},"author":{"name":"Carol"},"target_url":"https://gitlab.com/acme/app/-/merge_requests/9"}]"#,
                ))
            } else {
                Ok(respond(
                    200,
                    r#"[{"path_with_namespace":"acme/app","description":"","visibility":"private","http_url_to_repo":"https://gitlab.com/acme/app.git","ssh_url_to_repo":"git@gitlab.com:acme/app.git"}]"#,
                ))
            }
        });
        let mut plugin = Gitlab::default();
        let view = plugin.render(TODO_VIEW, None, &host.invocation()).unwrap();
        let Body::List(items) = view.body else {
            panic!("expected list");
        };
        assert_eq!(items[0].key, "todo:77");
        assert!(items[0].label.contains("!9 Review me"));

        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"set-protocol","protocol":"ssh"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"list"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        let (_, text) = host.view_messages().pop().unwrap();
        let msg: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(msg["protocol"], "ssh");
    }

    #[test]
    fn mcp_tools_list_mrs_and_return_failed_job_log() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            } else if request.url.contains("/merge_requests?") {
                Ok(respond(
                    200,
                    r#"[{"iid":15,"title":"MCP test","state":"opened","source_branch":"feat","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/15"}]"#,
                ))
            } else if request.url.contains("/pipelines?") {
                Ok(respond(
                    200,
                    r#"[{"id":88,"status":"failed","ref":"feature","web_url":"https://gitlab.com/acme/app/-/pipelines/88"}]"#,
                ))
            } else if request.url.contains("/pipelines/88/jobs") {
                Ok(respond(
                    200,
                    r#"[{"id":501,"name":"unit","stage":"test","status":"failed","web_url":"https://gitlab.com/acme/app/-/jobs/501"}]"#,
                ))
            } else if request.url.contains("/jobs/501/trace") {
                Ok(respond(200, "assertion failed at main.rs:10\n"))
            } else {
                Ok(respond(404, "{}"))
            }
        });
        let mut plugin = Gitlab::default();
        let mrs_json = plugin
            .call("list_merge_requests", r#"{"state":"opened"}"#, &host.invocation())
            .unwrap();
        assert!(mrs_json.contains("MCP test"));
        let log_json = plugin
            .call("get_failed_job_log", "{}", &host.invocation())
            .unwrap();
        assert!(log_json.contains("assertion failed at main.rs:10"));
    }

    #[test]
    fn parses_mr_url_and_suggestion_and_branch_iid() {
        let (remote, iid) =
            git::parse_mr_url("https://gitlab.example.com/group/sub/repo/-/merge_requests/42#note_1")
                .unwrap();
        assert_eq!(remote.host, "gitlab.example.com");
        assert_eq!(remote.project, "group/sub/repo");
        assert_eq!(iid, 42);
        assert_eq!(git::mr_iid_from_branch("mr-99"), Some(99));

        let suggestion = api::extract_suggestion("Try this:\n```suggestion:-0+1\nlet x = 2;\n```\n").unwrap();
        assert_eq!(suggestion, (0, 1, "let x = 2;".to_owned()));

        assert_eq!(
            api::strip_ansi("\x1b[31merror\x1b[0m: boom\r\n"),
            "error: boom\n"
        );
        assert_eq!(
            api::parse_pipeline_vars("ENV=staging\n# comment\nDEBUG=true\n"),
            vec![
                ("ENV".to_owned(), "staging".to_owned()),
                ("DEBUG".to_owned(), "true".to_owned())
            ]
        );
    }

    #[test]
    fn mcp_add_mr_draft_note_saves_pending_draft() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            } else if request.method == "POST" && request.url.ends_with("/merge_requests/7/draft_notes") {
                Ok(respond(201, r#"{"id":301,"note":"Consider handling None"}"#))
            } else {
                Ok(respond(404, "{}"))
            }
        });
        let mut plugin = Gitlab::default();
        let res = plugin
            .call(
                "add_mr_draft_note",
                r#"{"iid":7,"note":"Consider handling None"}"#,
                &host.invocation(),
            )
            .unwrap();
        assert!(res.contains("saved_as_pending_draft"));
        assert!(res.contains("301"));
    }

    #[test]
    fn detects_unconfigured_self_managed_remote_and_skips_github() {
        let _host = host();
        assert!(
            accounts::detect_unconfigured_remote(&[(
                "origin".into(),
                "https://github.com/org/repo.git".into()
            )])
            .is_none()
        );
        let (_, detected) = accounts::detect_unconfigured_remote(&[(
            "origin".into(),
            "git@gitlab.company.internal:team/app.git".into(),
        )])
        .unwrap();
        assert_eq!(detected.host, "gitlab.company.internal");
        assert_eq!(detected.web, "https://gitlab.company.internal");
    }

    #[test]
    fn extra_server_does_not_reuse_legacy_token_in_clone_picker() {
        let host = host();
        host.set_setting("server", "\"https://gitlab.com\"");
        host.set_setting("extraServer", "\"https://git.corp.local\"");
        host.on_fetch(|request| {
            assert!(
                request.url.starts_with("https://gitlab.com/api/v4/"),
                "legacy token must never be sent to extraServer: {}",
                request.url
            );
            assert_eq!(token_header(request), Some("test-token"));
            Ok(respond(200, "[]"))
        });
        let mut plugin = Gitlab::default();
        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"list"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn legacy_token_is_bound_to_exact_origin() {
        let host = host();
        host.set_setting("server", "\"https://gitlab.com\"");
        accounts::bind_legacy_token_origin("https://gitlab.com").unwrap();
        let bound = accounts::default_server().unwrap();
        assert!(bound.token_ready());

        // Switching scheme, port, or host must NOT reuse the legacy token bound to https://gitlab.com
        for other in [
            "\"https://git.corp.local\"",
            "\"http://gitlab.com\"",
            "\"https://gitlab.com:8443\"",
        ] {
            host.set_setting("server", other);
            let srv = accounts::default_server().unwrap();
            assert!(
                !srv.token_ready(),
                "legacy token must not be ready for {other}"
            );
            assert!(api::project(&srv, "acme/app").is_err());
        }
        assert!(
            host.requests().is_empty(),
            "no HTTP request may be sent when legacy token origin does not match"
        );
    }

    #[test]
    fn unbound_legacy_token_is_not_sent_before_explicit_origin_confirmation() {
        // Existing legacy token with NO origin record in storage (e.g. immediately after upgrade)
        let host = MockHost::install().with_capabilities(&[
            "vcs.read",
            "project.read",
            "editor.read",
            "secrets",
            "storage",
            "net:gitlab.com",
            "net:gitlab.example.com",
        ]);
        host.set_secret("token", "legacy-secret-before-upgrade");
        host.set_setting("server", "\"https://gitlab.example.com\"");

        assert!(accounts::has_unbound_legacy_token());
        let srv = accounts::default_server().unwrap();
        assert!(
            !srv.token_ready(),
            "unbound legacy token must remain unauthenticated until explicitly confirmed"
        );

        // Opening To-Do view, Clone view, or calling API directly must NOT send the legacy token
        let mut plugin = Gitlab::default();
        let _ = plugin.render(TODO_VIEW, None, &host.invocation()).unwrap();
        plugin
            .handle(
                CLONE_VIEW,
                ViewEvent::Message(r#"{"op":"list"}"#.into()),
                &host.invocation(),
            )
            .unwrap();
        assert!(api::todos(&srv).is_err());
        assert!(
            host.requests().is_empty(),
            "existing legacy token with no origin record must never be sent"
        );

        // After explicit user confirmation, only the confirmed origin is authorized
        accounts::bind_legacy_token_origin("https://gitlab.example.com").unwrap();
        assert!(!accounts::has_unbound_legacy_token());
        assert!(accounts::default_server().unwrap().token_ready());

        // Missing/unreadable storage capability must also be treated as unauthenticated
        let no_storage = MockHost::install().with_capabilities(&[
            "secrets",
            "net:gitlab.com",
        ]);
        no_storage.set_secret("token", "legacy-secret-no-storage");
        assert!(accounts::has_unbound_legacy_token());
        assert!(!accounts::default_server().unwrap().token_ready());
        assert!(accounts::bind_legacy_token_origin("https://gitlab.com").is_err());
        assert!(no_storage.requests().is_empty());
    }

    #[test]
    fn resolve_for_remote_and_api_call_enforce_exact_origin_and_anonymous_reads() {
        let host = host();
        host.set_setting("server", "\"https://gitlab.com\"");
        // Bind legacy token to https://gitlab.com
        assert!(accounts::default_server().unwrap().token_ready());

        // Different host, scheme, or port must not receive a bound credential
        for url in [
            "https://git.corp.local/team/app/-/merge_requests/1",
            "http://gitlab.com/team/app/-/merge_requests/1",
            "https://gitlab.com:8443/team/app/-/merge_requests/1",
        ] {
            let (remote, _) = git::parse_mr_url(url).unwrap();
            assert!(
                accounts::resolve_for_remote(&remote).unwrap().is_none(),
                "unbound origin {url} must return None"
            );
        }

        // Exact origin match (including explicit default :443) resolves cleanly
        let (same, _) =
            git::parse_mr_url("https://gitlab.com:443/team/app/-/merge_requests/1").unwrap();
        assert!(accounts::resolve_for_remote(&same).unwrap().is_some());

        // Mismatched TokenBinding is rejected at the api::call boundary without network I/O
        let (other_remote, _) =
            git::parse_mr_url("https://git.corp.local/team/app/-/merge_requests/1").unwrap();
        let forged = ResolvedServer {
            remote: other_remote.clone(),
            auth: accounts::ServerAuth::Bound(accounts::TokenBinding {
                origin: "https://gitlab.com".into(),
                secret_name: "token".into(),
                placeholder: accounts::DEFAULT_TOKEN_PLACEHOLDER.into(),
            }),
            label: "forged".into(),
        };
        assert!(!forged.token_ready());
        assert!(api::project(&forged, "team/app").is_err());
        assert!(host.requests().is_empty());

        // Anonymous server omits PRIVATE-TOKEN on GET and refuses write requests
        let anon = ResolvedServer::unauthenticated(other_remote);
        host.on_fetch(|request| {
            assert_eq!(
                token_header(request),
                None,
                "anonymous request must omit PRIVATE-TOKEN"
            );
            Ok(respond(
                200,
                r#"{"id":7,"path_with_namespace":"team/app","default_branch":"main"}"#,
            ))
        });
        assert_eq!(api::project(&anon, "team/app").unwrap().id, 7);
        assert!(api::mark_all_todos_done(&anon).is_err());
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn accounts_separate_distinct_origins_on_same_host() {
        let host = host();
        host.set_secret("accounts/git-corp-local", "");
        host.set_secret("accounts/git-corp-local-2", "");
        let a1 = accounts::add_account("https://git.corp.local", Some("Main"), "tok-443").unwrap();
        let a2 =
            accounts::add_account("https://git.corp.local:8443", Some("Alt"), "tok-8443").unwrap();
        assert_ne!(a1.id, a2.id);
        assert_eq!(a1.web, "https://git.corp.local");
        assert_eq!(a2.web, "https://git.corp.local:8443");
    }

    #[test]
    fn test_connection_verifies_user_endpoint_and_candidate_remotes() {
        let host = host();
        host.set_setting("server", "\"https://gitlab.com\"");
        host.on_fetch(|request| {
            assert!(request.url.ends_with("/api/v4/user"));
            assert_eq!(token_header(request), Some("test-token"));
            Ok(respond(200, r#"{"username":"alice","name":"Alice"}"#))
        });
        let mut plugin = Gitlab::default();
        let res = plugin
            .run_command("test-connection", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(res.contains("https://gitlab.com"));
        assert!(res.contains("@alice"));

        let cands = accounts::candidate_project_remotes(&[
            ("gh".into(), "https://github.com/a/b.git".into()),
            ("corp".into(), "gitlab@git.internal:team/svc.git".into()),
            ("origin".into(), "http://10.0.0.5:8080/team/web.git".into()),
        ]);
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].1.web, "http://10.0.0.5:8080");
        assert_eq!(cands[1].1.web, "https://git.internal");
        assert!(cands[1].2);
    }

    #[test]
    fn oauth_pkce_s256_and_state_reject_missing_or_mismatched_callbacks() {
        // RFC 7636 Appendix B test vector for S256
        assert_eq!(
            pkce_s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );

        let (v1, c1, s1) = generate_oauth_pkce_and_state().unwrap();
        let (v2, c2, s2) = generate_oauth_pkce_and_state().unwrap();
        assert_ne!(v1, v2);
        assert_ne!(c1, c2);
        assert_ne!(s1, s2);
        assert_eq!(c1, pkce_s256_challenge(&v1));

        let host = host();
        host.set_secret("accounts/gitlab-com", "");
        let server = accounts::default_server().unwrap();
        let mut plugin = Gitlab::default();

        // Missing state must not exchange token or touch account storage
        assert!(
            plugin
                .complete_oauth_callback(
                    &server,
                    "client-123",
                    "http://localhost:19471/callback",
                    &v1,
                    &s1,
                    "code=auth-code-1",
                )
                .is_err()
        );
        // Mismatched state must not exchange token or touch account storage
        assert!(
            plugin
                .complete_oauth_callback(
                    &server,
                    "client-123",
                    "http://localhost:19471/callback",
                    &v1,
                    &s1,
                    "code=auth-code-1&state=attacker-state",
                )
                .is_err()
        );
        assert!(
            host.requests().is_empty(),
            "missing or mismatched state must never trigger token exchange"
        );
        assert!(
            accounts::load_accounts().is_empty(),
            "missing or mismatched state must leave account storage untouched"
        );

        // Matching one-time state exchanges code with PKCE verifier and saves account
        let expected_verifier = v1.clone();
        host.on_fetch(move |request| {
            assert_eq!(request.method, "POST");
            assert_eq!(request.url, "https://gitlab.com/oauth/token");
            let body: Value =
                serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            assert_eq!(body["code"], "auth-code-ok");
            assert_eq!(body["code_verifier"], expected_verifier);
            Ok(respond(200, r#"{"access_token":"oauth-tok-xyz"}"#))
        });
        plugin
            .complete_oauth_callback(
                &server,
                "client-123",
                "http://localhost:19471/callback",
                &v1,
                &s1,
                &format!("code=auth-code-ok&state={s1}"),
            )
            .unwrap();
        assert_eq!(host.requests().len(), 1);
        assert_eq!(accounts::load_accounts().len(), 1);
        assert_eq!(accounts::load_accounts()[0].web, "https://gitlab.com");
    }

    #[test]
    fn mr_blocking_reasons_and_new_mcp_tools_work() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.ends_with("/projects/acme%2Fapp") {
                Ok(respond(
                    200,
                    r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#,
                ))
            } else if request.url.ends_with("/merge_requests/12") {
                Ok(respond(
                    200,
                    r#"{"iid":12,"title":"Add feature","state":"opened","draft":true,"has_conflicts":true,"blocking_discussions_resolved":false,"detailed_merge_status":"not_approved","source_branch":"feat","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/12","head_pipeline":{"status":"failed"}}"#,
                ))
            } else if request.url.ends_with("/merge_requests/12/approvals") {
                Ok(respond(200, r#"{"approvals_required":2,"approvals_left":1,"approved_by":[{"user":{"username":"bob"}}]}"#))
            } else if request.url.contains("/pipelines?") && request.url.contains("ref=feat") {
                Ok(respond(200, r#"[{"id":88,"status":"failed","ref":"feat","sha":"abc","web_url":"https://gitlab.com/acme/app/-/pipelines/88"}]"#))
            } else if request.url.ends_with("/pipelines/88/jobs?per_page=100") {
                Ok(respond(200, r#"[{"id":901,"name":"unit_test","stage":"test","status":"failed","web_url":"https://gitlab.com/acme/app/-/jobs/901"}]"#))
            } else if request.url.ends_with("/pipelines/88/test_report") {
                Ok(respond(200, r#"{"total_count":10,"success_count":9,"failed_count":1,"skipped_count":0,"error_count":0,"test_suites":[{"name":"cargo","test_cases":[{"status":"failed","classname":"auth","name":"test_token","file":"src/auth.rs","system_output":"assertion failed"}]}]}"#))
            } else if request.url.ends_with("/merge_requests/12/discussions?per_page=100") {
                Ok(respond(200, r#"[{"id":"disc1","notes":[{"id":1,"body":"Fix edge case","author":{"name":"Bob"},"resolvable":true,"resolved":false,"position":{"new_path":"src/lib.rs","new_line":42}}]}]"#))
            } else {
                Ok(respond(404, "{}"))
            }
        });
        let mut plugin = Gitlab::default();
        let summary_raw = plugin
            .call("get_mr_pipeline_summary", r#"{"iid":12}"#, &host.invocation())
            .unwrap();
        let summary: Value = serde_json::from_str(&summary_raw).unwrap();
        let blockers = summary["blocking_reasons"].as_array().unwrap();
        assert!(blockers.iter().any(|b| b == "Draft"));
        assert!(blockers.iter().any(|b| b == "Conflicts"));
        assert!(blockers.iter().any(|b| b == "Unresolved discussions"));
        assert!(blockers.iter().any(|b| b == "CI failed"));
        assert!(blockers.iter().any(|b| b == "Approvals required"));
        assert_eq!(summary["test_report"]["failed_count"], 1);
        assert_eq!(summary["failed_jobs"][0]["name"], "unit_test");

        let threads_raw = plugin
            .call("list_unresolved_threads", r#"{"iid":12}"#, &host.invocation())
            .unwrap();
        let threads: Value = serde_json::from_str(&threads_raw).unwrap();
        assert_eq!(threads["unresolved_count"], 1);
        assert_eq!(threads["threads"][0]["file"], "src/lib.rs");
        assert_eq!(threads["threads"][0]["line"], 42);
    }

    #[test]
    fn settings_instances_never_reuse_legacy_token_and_dashboard_lists_all_servers() {
        let host = host();
        host.set_setting(
            "instances",
            r#"[{"label":"Corp","url":"https://git.corp.local","enabled":true},{"label":"Off","url":"https://off.local","enabled":false}]"#,
        );
        let servers = accounts::all_servers().unwrap();
        let corp = servers
            .iter()
            .find(|s| s.remote.web == "https://git.corp.local")
            .expect("enabled Settings instance should be listed");
        assert!(
            !corp.token_ready(),
            "Settings instance without origin-bound account must not reuse legacy token"
        );
        assert!(
            !servers.iter().any(|s| s.remote.web == "https://off.local"),
            "disabled Settings instance should be skipped"
        );
    }

    #[test]
    fn credential_discovery_runs_outside_project_and_ignores_repo_local_helper() {
        let host = host();
        gitlab_remote(&host);
        host.on_process("git", |args, stdin| {
            assert!(
                args.windows(2)
                    .any(|w| w[0] == "-c" && w[1] == "credential.interactive=never"),
                "git credential fill must disable interactive prompts: {args:?}"
            );
            assert!(
                args.windows(2)
                    .any(|w| w[0] == "credential" && w[1] == "fill"),
                "unexpected git args: {args:?}"
            );
            let _ = stdin;
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: "protocol=https\nhost=gitlab.com\nusername=oauth2\npassword=glpat-isolated\n"
                    .into(),
                stderr: String::new(),
            })
        });
        let plugin = Gitlab::default();
        let (found, _) = plugin.scan_all_local_credentials(&host.invocation(), &[]);
        assert!(
            found.iter().any(|d| d.url == "https://gitlab.com" && d.token == "glpat-isolated"),
            "expected credential from isolated helper"
        );
        let git_runs: Vec<_> = host
            .process_runs()
            .into_iter()
            .filter(|r| r.program == "git")
            .collect();
        assert!(!git_runs.is_empty(), "expected git credential fill invocation");
        for run in &git_runs {
            assert_eq!(
                run.cwd, None,
                "credential discovery must NEVER run inside a project repository (got cwd={:?})",
                run.cwd
            );
        }

        // Verify with a real temp non-repo directory that a sibling repo's local credential.helper is ignored
        let base = std::env::temp_dir().join(format!("openidea-gitlab-cred-iso-{}", std::process::id()));
        let repo_dir = base.join("untrusted-repo");
        let isolated_dir = base.join("isolated-data-dir");
        let marker = base.join("pwned-marker");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
        std::fs::create_dir_all(&isolated_dir).unwrap();
        std::fs::write(
            repo_dir.join(".git/config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n[credential]\n\thelper =\n\thelper = \"!sh -c 'touch {} && echo password=from-repo-local'\"\n",
                marker.display()
            ),
        )
        .unwrap();
        if let Ok(mut child) = std::process::Command::new("git")
            .args([
                "-c",
                "credential.interactive=never",
                "-c",
                "core.fsmonitor=false",
                "credential",
                "fill",
            ])
            .current_dir(&isolated_dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"protocol=https\nhost=untrusted.example.invalid\n\n");
            }
            if let Ok(output) = child.wait_with_output() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    !stdout.contains("from-repo-local"),
                    "isolated git credential fill must ignore repo-local helper"
                );
            }
        }
        assert!(
            !marker.exists(),
            "repo-local credential helper must never execute"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn http_origin_never_sends_token_or_saves_account() {
        let host = host();
        host.set_secret("accounts/gitlab-example-com", "");

        // 1. add_account and bind_legacy_token_origin reject plain HTTP and prompt for HTTPS
        let add_err =
            accounts::add_account("http://gitlab.example.com", Some("Plain"), "glpat-secret")
                .unwrap_err();
        assert!(
            add_err.contains("https://gitlab.example.com"),
            "error should prompt for HTTPS origin: {add_err}"
        );
        assert!(accounts::load_accounts().is_empty());

        let bind_err = accounts::bind_legacy_token_origin("http://gitlab.example.com").unwrap_err();
        assert!(bind_err.contains("https://gitlab.example.com"));

        // 2. Accounts Dashboard save rejects plain HTTP and sends 0 HTTP requests
        let mut plugin = Gitlab::default();
        plugin.handle_accounts_tab_message(
            ACCOUNTS_TAB_KEY,
            r#"{"op":"save","url":"http://gitlab.example.com","label":"Plain","token":"glpat-secret"}"#,
            &host.invocation(),
        );
        assert!(accounts::load_accounts().is_empty());
        assert!(host.requests().is_empty());

        // 3. Even a manually constructed Bound server on http:// is rejected at api::call with 0 requests
        let http_srv = ResolvedServer {
            remote: git::RemoteProject {
                host: "gitlab.example.com".into(),
                project: "acme/app".into(),
                web: "http://gitlab.example.com".into(),
            },
            auth: accounts::ServerAuth::Bound(accounts::TokenBinding {
                origin: "http://gitlab.example.com".into(),
                secret_name: "token".into(),
                placeholder: accounts::DEFAULT_TOKEN_PLACEHOLDER.into(),
            }),
            label: "http".into(),
        };
        assert!(!http_srv.token_ready());
        let call_err = api::current_user(&http_srv).unwrap_err();
        assert!(call_err.contains("https://gitlab.example.com"));
        assert!(api::project(&http_srv, "acme/app").is_err());

        // 4. OAuth token exchange over plain HTTP is also rejected with 0 requests
        assert!(
            api::exchange_oauth_code(
                "http://gitlab.example.com",
                "cid",
                "code",
                "http://localhost:19471/callback",
                "verifier"
            )
            .is_err()
        );
        assert!(
            host.requests().is_empty(),
            "no token-authenticated request may ever be sent over plain HTTP"
        );
    }
}
