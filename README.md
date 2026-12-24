# GitLab for OpenIDEA

GitLab.com and self-managed GitLab integration for OpenIDEA (Plugin API 1.26).

Plugin id: `ruyimg.gitlab` (`engines.openidea = "^1.26"`).

## Features

- **Multi-instance accounts (`secretGroups`)**: Configure multiple GitLab.com / self-managed instances via **GitLab: Manage Accounts**, or use the default **GitLab server** setting + `token` secret. Remotes are matched automatically by host.
- **Get from Version Control (`cloneSources`)**: Lists projects across configured accounts with HTTPS/SSH toggle and live filtering.
- **Merge Requests & Inline Code Review**:
  - List and filter MRs (state & scope) with unread count badge (`views.set-badge`) and item right-click context menu.
  - Rich MR detail editor tab (`webTabs`) with discussions, comments, replies, resolve/unresolve, Draft/Ready toggle, Close/Reopen, Approve/Unapprove, and Merge options (Squash, Delete source branch, Merge when pipeline succeeds).
  - Native **MR Changes** review tree (`change-review`) and inline diff review (`open_review_diff` / `open_review_diff_at` / `diff-review-action`) for reading, creating, replying to, and resolving line comments directly in the IDE diff viewer.
  - Create MRs using remote paginated search (`pick_search`) for target branches, reviewers, assignees, and labels; check out MR branches; compare MR revisions in the native Compare tool window (`open_revision_comparison`).
- **CI/CD Pipelines & Job Logs**:
  - Expandable `Pipeline → Stage → Job` tree with current-branch filter.
  - In-IDE job trace viewer (`open_content_tab` + `GitLab CI` Output channel) with Refresh / Retry / Cancel / Open in Browser actions.
  - Run new pipelines, play manual jobs, retry/cancel pipelines or jobs, and watch running pipelines in the background (`events.schedule` + `tasks.begin-detached`) with completion notifications.
- **Issues**: List, filter, inspect/comment/close/reopen in rich detail tabs, and create with description, labels, assignees, and milestone.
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

- `net:setting:server` / `net.http:setting:server`: Connects to the self-managed GitLab host configured in **Settings › Plugins › GitLab › GitLab server** (and plain HTTP when its URL is `http://`).
- `net:setting:extraServer` / `net.http:setting:extraServer`: Connects to the optional second self-managed GitLab host configured in **Settings › Plugins › GitLab › Additional GitLab server**.
- `process:git`: Runs `git` with validated arguments only (checking out MR branches/worktrees, stashing dirty working trees on confirmation, and pushing shared or unpushed branches).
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
