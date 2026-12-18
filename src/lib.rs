//! GitLab.com and self-managed GitLab for OpenIDEA.
//!
//! The clone pane is a `cloneSources` page: it never clones by itself. A click
//! posts the repository URL to the Get from Version Control dialog, and a
//! double click asks that dialog to clone.

mod api;
mod git;

use openidea_plugin::host::{self, Invocation};
use openidea_plugin::views::{Body, Button, ListItem, View, ViewEvent, Views};
use openidea_plugin::{
    Error, Event, EventKind, FileKind, NotificationLevel, PickItem, Plugin, Range, StatusItem,
    register_plugin,
};
use serde_json::{Value, json};

const CLONE_VIEW: &str = "cloneSources/gitlab";
const MR_VIEW: &str = "merge-requests";
const PIPE_VIEW: &str = "pipelines";
const ISSUE_VIEW: &str = "issues";
const STATUS_ID: &str = "branch-mr";

#[derive(Default)]
struct Gitlab {
    repos: Option<Vec<api::Repo>>,
    truncated: bool,
    /// Keys shown in the view that was rendered last, and the page to open.
    links: Vec<(String, String)>,
    selected_mr: Option<u64>,
}

register_plugin!(Gitlab, views);

impl Plugin for Gitlab {
    fn activate(&mut self, ctx: &openidea_plugin::Context) -> Result<(), Error> {
        if ctx.has("events") {
            host::subscribe(EventKind::VcsChanged)?;
        }
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "open-on-gitlab" => self.open_on_gitlab(ctx, false),
            "copy-link" => self.open_on_gitlab(ctx, true),
            "create-merge-request" => self.create_merge_request(ctx),
            "checkout-merge-request" => self.checkout_selected(ctx),
            "approve-merge-request" => self.approve_selected(ctx),
            "merge-merge-request" => self.merge_selected(ctx),
            "create-snippet" => self.create_snippet(ctx),
            "share-project" => self.share_project(ctx),
            "create-issue" => self.create_issue(ctx),
            "create-token" => self.create_token(),
            "show-merge-requests" => {
                host::reveal_view(MR_VIEW)?;
                Ok(None)
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        if events
            .iter()
            .any(|event| matches!(event, Event::VcsChanged(_)))
        {
            refresh_status(ctx);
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
            MR_VIEW => self.render_merge_requests(ctx),
            PIPE_VIEW => self.render_pipelines(ctx),
            ISSUE_VIEW => self.render_issues(ctx),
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
        match event {
            ViewEvent::Button(id) => self.on_button(view, &id, ctx),
            ViewEvent::Select(key) => {
                self.note_selection(view, &key);
                Ok(())
            }
            ViewEvent::Activate(key) => {
                self.open_link(&key);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl Gitlab {
    fn on_button(&mut self, view: &str, id: &str, ctx: &Invocation) -> Result<(), Error> {
        match (view, id) {
            (_, "refresh") => host::refresh_view(view),
            (MR_VIEW, "create") => {
                self.create_merge_request(ctx)?;
            }
            (MR_VIEW, "checkout") => {
                self.checkout_selected(ctx)?;
            }
            (MR_VIEW, "approve") => {
                self.approve_selected(ctx)?;
            }
            (MR_VIEW, "merge") => {
                self.merge_selected(ctx)?;
            }
            (ISSUE_VIEW, "create") => {
                self.create_issue(ctx)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn note_selection(&mut self, view: &str, key: &str) {
        if view == MR_VIEW {
            self.selected_mr = key.strip_prefix("mr:").and_then(|iid| iid.parse().ok());
        }
    }

    fn open_link(&self, key: &str) {
        if let Some((_, url)) = self.links.iter().find(|(item, _)| item == key) {
            let _ = host::open_url(url);
        }
    }

    fn render_merge_requests(&mut self, ctx: &Invocation) -> Result<View, Error> {
        let work = match require_work(ctx)? {
            Ok(work) => work,
            Err(message) => return Ok(show(&message, mr_buttons(), None)),
        };
        let Some(meta) = require_meta(&work)? else {
            return Ok(show(
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                ),
                mr_buttons(),
                Some(&work.server.project),
            ));
        };
        let mrs = match api::merge_requests(&work.server, meta.id, None) {
            Ok(mrs) => mrs,
            Err(error) => return Ok(show(&error, mr_buttons(), Some(&work.server.project))),
        };
        if mrs.is_empty() {
            self.links.clear();
            return Ok(show(
                t("No open merge requests.", "没有打开的合并请求。"),
                mr_buttons(),
                Some(&work.server.project),
            ));
        }
        let mut items = Vec::new();
        let mut links = Vec::new();
        for mr in mrs {
            let key = format!("mr:{}", mr.iid);
            let mut detail = format!("{} → {}", mr.source, mr.target);
            if mr.draft {
                detail = format!("{} · {detail}", t("draft", "草稿"));
            }
            items.push(
                ListItem::new(&key, &format!("!{} {}", mr.iid, mr.title))
                    .icon("branch")
                    .detail(&detail),
            );
            links.push((key, mr.web_url));
        }
        self.links = links;
        Ok(with_buttons(View::new(Body::List(items)), mr_buttons()).status(&work.server.project))
    }

    fn render_pipelines(&mut self, ctx: &Invocation) -> Result<View, Error> {
        let buttons = vec![Button::new("refresh", t("Refresh", "刷新")).icon("refresh")];
        let work = match require_work(ctx)? {
            Ok(work) => work,
            Err(message) => return Ok(show(&message, buttons, None)),
        };
        let Some(meta) = require_meta(&work)? else {
            return Ok(show(
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                ),
                buttons,
                Some(&work.server.project),
            ));
        };
        let pipelines = match api::pipelines(&work.server, meta.id) {
            Ok(pipelines) => pipelines,
            Err(error) => return Ok(show(&error, buttons, Some(&work.server.project))),
        };
        if pipelines.is_empty() {
            self.links.clear();
            return Ok(show(
                t("No pipelines.", "没有流水线。"),
                buttons,
                Some(&work.server.project),
            ));
        }
        let mut items = Vec::new();
        let mut links = Vec::new();
        for pipeline in pipelines {
            let key = format!("pipe:{}", pipeline.id);
            items.push(
                ListItem::new(&key, &format!("#{} {}", pipeline.id, pipeline.status))
                    .icon("run")
                    .detail(&pipeline.git_ref),
            );
            links.push((key, pipeline.web_url));
        }
        self.links = links;
        Ok(with_buttons(View::new(Body::List(items)), buttons).status(&work.server.project))
    }

    fn render_issues(&mut self, ctx: &Invocation) -> Result<View, Error> {
        let work = match require_work(ctx)? {
            Ok(work) => work,
            Err(message) => return Ok(show(&message, issue_buttons(), None)),
        };
        let Some(meta) = require_meta(&work)? else {
            return Ok(show(
                t(
                    "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
                    "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
                ),
                issue_buttons(),
                Some(&work.server.project),
            ));
        };
        let issues = match api::issues(&work.server, meta.id) {
            Ok(issues) => issues,
            Err(error) => return Ok(show(&error, issue_buttons(), Some(&work.server.project))),
        };
        if issues.is_empty() {
            self.links.clear();
            return Ok(show(
                t("No open issues.", "没有打开的议题。"),
                issue_buttons(),
                Some(&work.server.project),
            ));
        }
        let mut items = Vec::new();
        let mut links = Vec::new();
        for issue in issues {
            let key = format!("issue:{}", issue.iid);
            items.push(
                ListItem::new(&key, &format!("#{} {}", issue.iid, issue.title)).icon("problems"),
            );
            links.push((key, issue.web_url));
        }
        self.links = links;
        Ok(
            with_buttons(View::new(Body::List(items)), issue_buttons())
                .status(&work.server.project),
        )
    }

    fn answer_clone_page(&mut self, text: &str) {
        let request: Value = serde_json::from_str(text).unwrap_or(Value::Null);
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
        if !api::token_ready() {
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
            let server = api::server()?;
            let (repos, truncated) = api::list_projects(&server)?;
            self.repos = Some(repos);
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
        Ok(json!({
            "op": "repos",
            "repos": listed,
            "labels": clone_labels(),
            "truncated": self.truncated,
            "lang": host::locale(),
        }))
    }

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
                &work.server.web,
                &work.server.project,
                &rev,
                &file.relative,
                file.start,
                file.end,
                file.directory,
            ),
            None => format!(
                "{}/{}/-/tree/{}",
                work.server.web,
                work.server.project,
                git::encode_component(&rev)
            ),
        };
        if copy {
            host::copy_to_clipboard(&url).map_err(explain)?;
            Ok(Some(
                t("Copied the GitLab link.", "已复制 GitLab 链接。").into(),
            ))
        } else {
            host::open_url(&url).map_err(explain)?;
            Ok(None)
        }
    }

    fn create_merge_request(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let source = work
            .branch
            .clone()
            .filter(|branch| git::safe_ref(branch))
            .ok_or_else(|| {
                Error::from(t(
                    "Check out a branch before creating a merge request.",
                    "创建合并请求前请先检出一个分支。",
                ))
            })?;
        let meta = load_meta(&work)?;
        let names = api::branches(&work.server, meta.id).unwrap_or_default();
        let target = if names.is_empty() {
            host::input(t("Target branch", "目标分支"), Some(&meta.default_branch))?
        } else {
            let items: Vec<_> = names.iter().map(|name| PickItem::new(name, name)).collect();
            host::pick(t("Target branch", "目标分支"), &items)?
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
        let Some(title) = host::input(t("Merge request title", "合并请求标题"), None)?
            .filter(|title| plain(title))
        else {
            return Ok(None);
        };
        let description = host::input_multiline(t("Description (optional)", "描述（可选）"), None)?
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
        if !host::confirm(
            t("Create the merge request?", "创建这个合并请求？"),
            &format!("{source} → {target}\n{title}"),
        )? {
            return Ok(None);
        }
        let mr = api::create_merge_request(
            &work.server,
            meta.id,
            &source,
            &target,
            title.trim(),
            &description,
            draft,
        )?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{}", t("Created", "已创建"), mr.iid),
        );
        if !mr.web_url.is_empty() {
            host::open_url(&mr.web_url)?;
        }
        host::refresh_view(MR_VIEW);
        refresh_status(ctx);
        Ok(None)
    }

    fn checkout_selected(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let Some(iid) = self.pick_mr(ctx)? else {
            return Ok(None);
        };
        self.checkout(ctx, iid)
    }

    fn checkout(&mut self, ctx: &Invocation, iid: u64) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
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

    fn approve_selected(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let Some(iid) = self.pick_mr(ctx)? else {
            return Ok(None);
        };
        if !host::confirm(
            t("Approve this merge request?", "批准这个合并请求？"),
            &format!("!{iid}"),
        )? {
            return Ok(None);
        }
        let work = work(ctx)?;
        let meta = load_meta(&work)?;
        api::approve(&work.server, meta.id, iid)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Approved", "已批准")),
        );
        host::refresh_view(MR_VIEW);
        Ok(None)
    }

    fn merge_selected(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let Some(iid) = self.pick_mr(ctx)? else {
            return Ok(None);
        };
        if !host::confirm(
            t("Merge this merge request?", "合并这个合并请求？"),
            &format!("!{iid}"),
        )? {
            return Ok(None);
        }
        let work = work(ctx)?;
        let meta = load_meta(&work)?;
        api::merge(&work.server, meta.id, iid)?;
        host::notify(
            NotificationLevel::Info,
            "GitLab",
            &format!("{} !{iid}", t("Merged", "已合并")),
        );
        host::refresh_view(MR_VIEW);
        refresh_status(ctx);
        Ok(None)
    }

    fn pick_mr(&mut self, ctx: &Invocation) -> Result<Option<u64>, Error> {
        if let Some(iid) = self.selected_mr {
            return Ok(Some(iid));
        }
        let work = work(ctx)?;
        let meta = load_meta(&work)?;
        let mrs = api::merge_requests(&work.server, meta.id, None)?;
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
        Ok(host::pick(t("Merge request", "合并请求"), &items)?.and_then(|iid| iid.parse().ok()))
    }

    fn create_issue(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let work = work(ctx)?;
        let meta = load_meta(&work)?;
        let Some(title) =
            host::input(t("Issue title", "议题标题"), None)?.filter(|title| plain(title))
        else {
            return Ok(None);
        };
        let issue = api::create_issue(&work.server, meta.id, title.trim())?;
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
        let work = work(ctx)?;
        let meta = load_meta(&work)?;
        let url = api::create_snippet(&work.server, meta.id, title.trim(), &name, &content)?;
        host::open_url(&url)?;
        Ok(None)
    }

    fn share_project(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
        let server = api::server()?;
        let remotes = project.vcs_remotes().map_err(explain)?;
        if let Ok((remote, parsed)) = match_remote(&server, &remotes) {
            let url = format!("{}/{}", server.web, parsed.project);
            host::open_url(&url)?;
            return Ok(Some(format!(
                "{} ({remote})",
                t(
                    "This project is already on GitLab.",
                    "这个项目已经在 GitLab 上。"
                )
            )));
        }
        let status = project.vcs_status().map_err(explain)?.ok_or_else(|| {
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
        let root = project.root().map_err(explain)?;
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
        let url = api::create_project(&server, name.trim(), &visibility)?;
        let Some(created) =
            git::parse_remote(&url).filter(|parsed| usable_clone_url(&url, &server.host))
        else {
            return Err(t(
                "GitLab returned a repository URL this plugin will not pass to git.",
                "GitLab 返回的仓库地址不能交给 git。",
            )
            .into());
        };
        let page = format!("{}/{}", server.web, created.project);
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
        let server = api::server()?;
        host::open_url(&format!(
            "{}/-/user_settings/personal_access_tokens?name=OpenIDEA&scopes=api,read_user",
            server.web
        ))?;
        Ok(None)
    }
}

struct Work {
    server: git::RemoteProject,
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

/// `Ok(Err(message))` when the project is not a GitLab checkout: the view says why.
/// Commands use [`work`], which returns the same failure.
fn require_work(ctx: &Invocation) -> Result<Result<Work, String>, Error> {
    match work(ctx) {
        Ok(work) => Ok(Ok(work)),
        Err(Error::Failed(message)) => Ok(Err(message)),
        Err(error) => Err(error),
    }
}

fn require_meta(work: &Work) -> Result<Option<api::ProjectMeta>, Error> {
    if !api::token_ready() {
        return Ok(None);
    }
    api::project(&work.server, &work.server.project)
        .map(Some)
        .map_err(Error::from)
}

fn load_meta(work: &Work) -> Result<api::ProjectMeta, Error> {
    if !api::token_ready() {
        return Err(t(
            "Add a personal access token in Settings › Plugins › GitLab › Secrets.",
            "请在「设置 › 插件 › GitLab › Secrets」填入个人访问令牌。",
        )
        .into());
    }
    api::project(&work.server, &work.server.project).map_err(Error::from)
}

fn work(ctx: &Invocation) -> Result<Work, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::from(t("Open a project first.", "请先打开一个项目。")))?;
    let server = api::server()?;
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
            project.vcs_remotes().map_err(explain)?
        } else {
            remotes
        };
        (remotes, branch, commit, relative)
    } else {
        let status = project.vcs_status().map_err(explain)?.unwrap_or_default();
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
            project.vcs_remotes().map_err(explain)?,
            status.branch,
            status.commit,
            relative,
        )
    };
    let (remote, parsed) = match_remote(&server, &remotes)?;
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
        server: git::RemoteProject {
            host: server.host,
            project: parsed.project,
            web: server.web,
        },
        remote,
        branch,
        commit,
        file,
    })
}

fn match_remote(
    server: &git::RemoteProject,
    remotes: &[(String, String)],
) -> Result<(String, git::RemoteProject), Error> {
    let mut found = Vec::new();
    for (name, url) in remotes {
        if let Some(parsed) = git::parse_remote(url)
            && git::same_host(&server.host, &parsed.host)
        {
            found.push((name.clone(), parsed));
        }
    }
    let Some((name, parsed)) = found
        .iter()
        .find(|(name, _)| name == "origin")
        .cloned()
        .or_else(|| found.first().cloned())
    else {
        return Err(no_remote(server).into());
    };
    if !git::safe_remote(&name) {
        return Err(t("The GitLab remote has a name git cannot be given as one argument. Rename it, then try again.", "GitLab 远程的名字不能作为 git 的一个参数。请先重命名再试。").into());
    }
    Ok((name, parsed))
}

fn no_remote(server: &git::RemoteProject) -> String {
    if zh() {
        format!(
            "这个项目在 {} 上没有 Git 远程。私有 GitLab 请在「设置 › 插件 › GitLab」填写服务器地址。",
            server.web
        )
    } else {
        format!(
            "This project has no Git remote on {}. For a private GitLab, set its URL in Settings › Plugins › GitLab.",
            server.web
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

/// Inclusive 1-based lines. A caret is that line. A selection that ends at column 0 does not include the following line.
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
    let document = editor.document().map_err(explain)?;
    let selections = editor.selections().map_err(explain)?;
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
    let output = project.run_process("git", args, None).map_err(explain)?;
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

fn explain(error: Error) -> Error {
    match error {
        Error::Denied(cap) if cap.starts_with("net") => {
            if zh() {
                Error::Failed(format!(
                    "尚未允许访问 {cap}。请在「设置 › 插件 › GitLab」批准这台服务器。"
                ))
            } else {
                Error::Failed(format!(
                    "{cap} is not granted. Approve this GitLab server in Settings › Plugins › GitLab."
                ))
            }
        }
        Error::Denied(cap) if cap.starts_with("process:") => Error::from(t(
            "Allow the plugin to run git in Settings › Plugins › GitLab.",
            "请在「设置 › 插件 › GitLab」允许插件运行 git。",
        )),
        Error::Denied(cap) if cap == "clipboard" => Error::from(t(
            "Allow clipboard access in Settings › Plugins › GitLab.",
            "请在「设置 › 插件 › GitLab」允许访问剪贴板。",
        )),
        other => other,
    }
}

fn refresh_status(ctx: &Invocation) {
    let item = status_item(ctx);
    let _ = host::set_window_status_item(STATUS_ID, &item);
}

fn status_item(ctx: &Invocation) -> StatusItem {
    let fallback = StatusItem {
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
    if !api::token_ready() {
        return fallback;
    }
    let Ok(work) = work(ctx) else {
        return fallback;
    };
    let Some(branch) = work.branch.clone() else {
        return fallback;
    };
    let Ok(meta) = api::project(&work.server, &work.server.project) else {
        return fallback;
    };
    let Ok(mrs) = api::merge_requests(&work.server, meta.id, Some(&branch)) else {
        return fallback;
    };
    match mrs.first() {
        Some(mr) => StatusItem {
            text: format!("MR !{}", mr.iid),
            tooltip: Some(mr.title.clone()),
            command: Some("show-merge-requests".into()),
        },
        None => fallback,
    }
}

fn mr_buttons() -> Vec<Button> {
    vec![
        Button::new("refresh", t("Refresh", "刷新")).icon("refresh"),
        Button::new("create", t("New merge request", "新建合并请求")).icon("add"),
        Button::new("checkout", t("Check out", "检出")).icon("branch"),
        Button::new("approve", t("Approve", "批准")),
        Button::new("merge", t("Merge", "合并")),
    ]
}

fn issue_buttons() -> Vec<Button> {
    vec![
        Button::new("refresh", t("Refresh", "刷新")).icon("refresh"),
        Button::new("create", t("New issue", "新建议题")).icon("add"),
    ]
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
    use openidea_plugin::{HttpRequest, HttpResponse, Position, RepositoryStatus};

    fn host() -> MockHost {
        let host = MockHost::install().with_capabilities(&[
            "secrets",
            "vcs.read",
            "project.read",
            "editor.read",
            "clipboard",
            "events",
            "process:git",
            "net:gitlab.com",
            "net:gitlab.example.com",
        ]);
        host.set_secret("token", "test-token");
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
            commit: Some("abc123".into()),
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
        host.on_fetch(|request| {
            assert_eq!(token_header(request), Some("test-token"));
            assert!(request.url.starts_with("https://gitlab.example.com/api/v4/projects?"), "{}", request.url);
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
        assert_eq!(
            message["repos"][0]["https"],
            "https://gitlab.example.com/acme/app.git"
        );
        assert_eq!(
            message["repos"][0]["ssh"],
            "git@gitlab.example.com:acme/app.git"
        );
        assert_eq!(message["repos"][0]["badge"], "private");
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
        let host = MockHost::install().with_capabilities(&["secrets", "net:gitlab.com"]);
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
    fn checkout_fetches_the_merge_request_ref_and_checks_it_out() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.contains("/merge_requests/") {
                return Ok(respond(200, r#"{"iid":7,"title":"Fix","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7"}"#));
            }
            if request.url.contains("/merge_requests") {
                return Ok(respond(200, r#"[{"iid":7,"title":"Fix","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7"}]"#));
            }
            Ok(respond(200, r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#))
        });
        host.on_process("git", |_, _| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        let mut plugin = Gitlab::default();
        plugin.selected_mr = Some(7);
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
        let mut plugin = Gitlab::default();
        plugin.selected_mr = Some(7);
        assert!(
            plugin
                .run_command("checkout-merge-request", &host.invocation(), None)
                .is_err()
        );
        assert!(host.process_runs().is_empty());
    }

    #[test]
    fn create_merge_request_posts_the_branch_and_title() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.method == "POST" {
                let body = String::from_utf8(request.body.clone().unwrap()).unwrap();
                assert!(body.contains("\"source_branch\":\"feature\""));
                assert!(body.contains("\"target_branch\":\"main\""));
                assert!(body.contains("\"draft\":true"));
                return Ok(respond(201, r#"{"iid":8,"title":"Ship it","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/8","draft":true}"#));
            }
            if request.url.contains("/repository/branches") {
                return Ok(respond(200, r#"[{"name":"main"},{"name":"feature"}]"#));
            }
            Ok(respond(200, r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#))
        });
        host.answer_next_prompt(Some(&["main"]));
        host.answer_next_prompt(Some(&["Ship it"]));
        host.answer_next_prompt(Some(&["notes"]));
        host.answer_next_prompt(Some(&["draft"]));
        host.answer_next_prompt(Some(&["yes"]));
        let mut plugin = Gitlab::default();
        plugin
            .run_command("create-merge-request", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.opened_urls(),
            ["https://gitlab.com/acme/app/-/merge_requests/8"]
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
            Ok(respond(201, r#"{"http_url_to_repo":"https://gitlab.com/acme/project.git","path_with_namespace":"acme/project"}"#))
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
                Ok(respond(200, r#"[{"iid":7,"title":"Fix login","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7"}]"#))
            } else {
                Ok(respond(200, r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#))
            }
        });
        let mut plugin = Gitlab::default();
        plugin.handle_events(&[Event::VcsChanged("/project".into())], &host.invocation());
        assert_eq!(host.status_items().get(STATUS_ID).unwrap().text, "MR !7");
    }

    #[test]
    fn merge_requests_render_and_open_in_the_browser() {
        let host = host();
        gitlab_remote(&host);
        host.on_fetch(|request| {
            if request.url.contains("/merge_requests") {
                Ok(respond(200, r#"[{"iid":7,"title":"Fix login","source_branch":"feature","target_branch":"main","web_url":"https://gitlab.com/acme/app/-/merge_requests/7","draft":false}]"#))
            } else {
                Ok(respond(200, r#"{"id":4,"path_with_namespace":"acme/app","default_branch":"main"}"#))
            }
        });
        let mut plugin = Gitlab::default();
        let view = plugin.render(MR_VIEW, None, &host.invocation()).unwrap();
        let Body::List(items) = view.body else {
            panic!("expected a list")
        };
        assert_eq!(items[0].key, "mr:7");
        plugin
            .handle(
                MR_VIEW,
                ViewEvent::Activate("mr:7".into()),
                &host.invocation(),
            )
            .unwrap();
        assert_eq!(
            host.opened_urls(),
            ["https://gitlab.com/acme/app/-/merge_requests/7"]
        );
    }
}
