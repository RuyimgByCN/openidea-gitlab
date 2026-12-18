# GitLab for OpenIDEA

Lists projects from GitLab.com or a self-managed GitLab in **Get from Version Control**, and works with the current repository: merge requests, pipelines, issues, snippets, and sharing a project.

Plugin id: `ruyimg.gitlab`. It needs OpenIDEA plugin API 1.24 (`engines.openidea = "^1.24"`).

## Private GitLab

Settings › Plugins › GitLab › **GitLab server** is the HTTPS (or HTTP) origin, for example `https://gitlab.example.com`. Leave it empty for `https://gitlab.com`. Applying the setting asks you to approve that host (`net:setting:server`, and `net.http:setting:server` when the URL is plain HTTP).

The personal access token is stored by the IDE. Requests send it as `PRIVATE-TOKEN: {{secret:token}}`. This plugin never reads the token. It needs the `api` and `read_user` scopes. **GitLab: Create Access Token** opens the token page on the configured server.

The clone list and every API call use that server. A repository action (open, merge request, pipeline) also requires a Git remote whose host is that server.

## Get from Version Control

The GitLab entry is a [`cloneSources`](https://github.com/l0ng-ai/openidea/blob/main/plugins/README.md) page. It asks the plugin for projects you are a member of (`GET /api/v4/projects?membership=true`, up to 500). Clicking a project fills the dialog URL (HTTPS or SSH). Double-clicking asks the dialog to clone. Git runs only after you confirm the dialog.

## Also included

- Merge requests: list, create (including draft), check out (`refs/merge-requests/<iid>/head`), approve, merge. The status bar shows the open request for the current branch.
- Pipelines and issues: list, open in the browser, create an issue.
- Open the current file on GitLab, or copy that link. A selection becomes a `#Lstart-end` anchor. A caret is one line.
- Create a private snippet from the selection, or from the caret line when nothing is selected.
- Share project: create a project, add an `origin` remote (`gitlab` when `origin` is already taken), and push the current branch.

`git` runs only with arguments this plugin builds: a remote name of letters, digits, `.`, `_` and `-`, and a numeric merge-request id. A remote URL from GitLab is refused if it has whitespace, a userinfo (`@`), or a different host.

## Not ported

These parts of the JetBrains GitLab plugins need a host this plugin API does not provide:

| JetBrains feature | Why it is not here |
| --- | --- |
| GitLab Duo code suggestions, chat, and the agent platform (marketplace 22325, and the Duo half of 22857) | Duo is GitLab's own language service and agent runtime. OpenIDEA already has its assistant. A second streaming agent, with Duo's auth and tool protocol, is not a plugin command or a view. |
| 1Password account integration | No 1Password host API. Use a personal access token. |
| Inline review comments on a diff | No merge-request review gutter. Open the merge request in the browser. |
| CI job logs and job traces inside the IDE | Pipelines are listed and open on GitLab. Streaming a job log would be a separate console, and the API can do it, but it is not this release. |
| Wiki, milestones, releases, security dashboards, value stream, requirements | Those are GitLab web pages, not editor actions. |

## Build

```sh
./build.sh
```

This copies `target/wasm32-wasip2/release/openidea_gitlab.wasm` to `dist/plugin.wasm`. The Rust SDK in `vendor/openidea-plugin` is OpenIDEA plugin API 1.24 (`253a0836afd90ef915b968f13eebc6f388255a14`).

Tests that do not need a GitLab host:

```sh
cargo test
```

Install the built package from Settings › Plugins, or point OpenIDEA at this directory once `dist/plugin.wasm` exists.
