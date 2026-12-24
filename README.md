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

## Build & Test

```sh
cargo test
./build.sh
```

`./build.sh` builds `target/wasm32-wasip2/release/openidea_gitlab.wasm` and copies it to `dist/plugin.wasm`.
The vendored Rust SDK in `vendor/openidea-plugin` is OpenIDEA Plugin API 1.26.0.
