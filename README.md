# GitLab for OpenIDEA

GitLab.com and self-managed GitLab integration for OpenIDEA (Plugin API 1.26).

Plugin id: `ruyimg.gitlab` (`engines.openidea = "^1.26"`).

## Features

- **Multi-instance accounts (`secretGroups` + `net:ask`)**: Configure unlimited GitLab.com / self-managed instances via **GitLab: Manage Accounts**, import existing credentials from Git Credential Helper / `glab` CLI / `~/.git-credentials`, or sign in via OAuth 2.0 PKCE. Remotes are matched automatically by host.
- **Get from Version Control (`cloneSources`)**: Lists projects across configured accounts with persistent HTTPS/SSH toggle and live filtering.
- **Merge Requests & Inline Code Review**:
  - List and filter MRs (state & scope) with incremental `updated_after` cache, unread count badge (`views.set-badge`), and item right-click context menu.
  - One-page **New Merge Request** form (`webTabs`) with branch picker, MR templates, reviewers/assignees/labels, draft/squash/delete-branch toggles, and automatic push of unpushed branches.
  - Rich MR detail editor tab (`webTabs`) with safe Markdown rendering, approval status (`Approved N/M`), inline metadata editing, discussion filters, Emoji reactions, edit/delete comments, Apply Suggested Changes locally, Pending Review (Draft Notes) bar, MR commits list, Rebase, and **Resolve Conflicts Locally**.
  - Native **MR Changes** review tree (`change-review`) with Viewed marks & `+N −M` stats, inline diff review (`open_review_diff` / `open_review_diff_at`), Next/Previous Unresolved Thread (`Alt+Down` / `Alt+Up`), auto-loaded branch review mode, Worktree checkout, and native revision comparison.
- **CI/CD Pipelines, Job Logs, Schedules & Registry**:
  - Expandable `Pipeline → Stage → Job` tree with current-branch filter.
  - In-IDE job trace viewer with ANSI escape stripping, automatic live tailing for running jobs, and Refresh / Retry / Cancel / Open on GitLab actions.
  - Run pipelines with custom `KEY=VALUE` variables, trigger Pipeline Schedules, play manual jobs, retry/cancel pipelines or jobs, watch running pipelines in the background (`events.schedule` + `tasks.begin-detached`), lint `.gitlab-ci.yml` with IDE diagnostics & before-commit checks, and browse Package / Container Registries.
- **Issues, To-Dos, Snippets, Releases & AI MCP**:
  - Issues list/filter/detail/metadata editing, To-Do List view with unread badge, Snippets browse/insert/create, Releases & Environments, Search Everywhere provider, and 5 MCP tools for OpenIDEA AI Agent (including `add_mr_draft_note` to save AI review feedback as pending drafts).
- **Git Log, Branch & Status Bar Menus**:
  - Right-click commits in Git Log (`git.log.context`) to open on GitLab, copy link, or view associated MRs.
  - Right-click branches (`git.branch.context`) to create an MR or open the branch on GitLab.
  - Status bar popup menu (`set_window_status_item_menu`) showing the current branch's MR and quick actions, auto-hidden outside GitLab repositories.
- **Snippets, Links & Sharing**: Open/copy file & line links, create project or personal snippets with visibility choice, and share local repositories to GitLab.

## Permissions & Capabilities

### Required

- `net:gitlab.com`: Connects to `gitlab.com` to load projects, merge requests, inline diffs, pipelines, CI lint, to-dos, and issues.
- `secrets`: Stores personal access tokens and OAuth tokens in the OS keychain and injects them into GitLab API requests (`PRIVATE-TOKEN: {{secret:...}}`). The plugin never reads secrets back.
- `storage`: Persists multi-instance server metadata (non-secret host/label), view filters, viewed file marks, MR list cache, and clone protocol preference.
- `vcs.read`: Reads the current repository, branch, remotes, commit log, and Git menu context.
- `project.read`: Resolves open files inside the Git repository and reads `.gitlab-ci.yml` and `.gitlab/merge_request_templates/*.md`.
- `editor.read`: Reads the active selection/caret for GitLab line links and snippet creation.

### Optional

- `net:ask`: Connects to any number of additional self-managed HTTPS GitLab servers configured via **GitLab: Manage Accounts** or **GitLab: Import Accounts from Machine Credentials** (OpenIDEA prompts once per new host and remembers your choice).
- `net:setting:server` / `net.http:setting:server`: Connects to the self-managed GitLab host configured in **Settings › Plugins › GitLab › GitLab server** (and plain HTTP when its URL is `http://`).
- `net:setting:extraServer` / `net.http:setting:extraServer`: Connects to the optional second self-managed GitLab host configured in **Settings › Plugins › GitLab › Additional GitLab server**.
- `fs.read:~/.config/glab-cli`: Reads `~/.config/glab-cli/config.yml` only when you run **GitLab: Import Accounts from Machine Credentials** to import logged-in `glab` hosts into OpenIDEA's keychain (`secretGroups`).
- `fs.read:~/.git-credentials`: Reads `~/.git-credentials` only when you run **GitLab: Import Accounts from Machine Credentials** and select GitLab hosts to import into OpenIDEA's keychain.
- `process:git`: Runs `git` with validated arguments only (querying `git credential fill` on user request, checking out MR branches/worktrees, stashing dirty working trees on confirmation, and pushing shared or unpushed branches).
- `project.write`: Applies GitLab merge request ```` ```suggestion ```` blocks locally when you click **Apply Locally**.
- `vcs.write`: Inserts selected GitLab issue references (`Closes #N` / `Fixes #N` / `Refs #N`) into the pending commit message.
- `editor.write`: Inserts a chosen GitLab snippet at the editor caret.
- `clipboard`: Copies GitLab links for files, commits, merge requests, pipelines, and issues.
- `events`: Updates the status bar, auto-loads branch MR review mode, handles inline diff review actions and job log tab actions, renders editor `#N`/`!N` decorations, lints `.gitlab-ci.yml` on save, and polls watched pipelines.

## Build & Test

```sh
cargo test
./build.sh
```

`./build.sh` builds `target/wasm32-wasip2/release/openidea_gitlab.wasm` and copies it to `dist/plugin.wasm`.
The vendored Rust SDK in `vendor/openidea-plugin` is OpenIDEA Plugin API 1.26.0.
