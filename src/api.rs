//! GitLab REST calls. The token stays in the IDE: requests name `{{secret:token}}`.

use openidea_plugin::HttpRequest;
use openidea_plugin::host;
use serde_json::Value;

use crate::git::{self, RemoteProject};

const TOKEN: &str = "{{secret:token}}";
const PAGES: u32 = 5;
const PER_PAGE: u32 = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    pub description: String,
    pub badge: String,
    pub https: String,
    pub ssh: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMeta {
    pub id: u64,
    pub path: String,
    pub default_branch: String,
    pub web_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub source: String,
    pub target: String,
    pub web_url: String,
    pub draft: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub iid: u64,
    pub title: String,
    pub web_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pipeline {
    pub id: u64,
    pub status: String,
    pub git_ref: String,
    pub web_url: String,
}

pub fn server() -> Result<RemoteProject, String> {
    git::server_from_setting(host::setting_string("server").as_deref())
}

pub fn token_ready() -> bool {
    host::secret_is_set("token")
}

pub fn list_projects(server: &RemoteProject) -> Result<(Vec<Repo>, bool), String> {
    let mut all = Vec::new();
    let mut truncated = false;
    for page in 1..=PAGES {
        let path = format!(
            "/projects?membership=true&order_by=last_activity_at&sort=desc&per_page={PER_PAGE}&page={page}"
        );
        let body = get(server, &path)?;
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

pub fn project(server: &RemoteProject, path: &str) -> Result<ProjectMeta, String> {
    let body = get(server, &format!("/projects/{}", git::encode_project(path)))?;
    parse_project(&body)
}

pub fn merge_requests(
    server: &RemoteProject,
    id: u64,
    source_branch: Option<&str>,
) -> Result<Vec<MergeRequest>, String> {
    let mut path = format!("/projects/{id}/merge_requests?state=opened&per_page=50");
    if let Some(branch) = source_branch {
        path.push_str("&source_branch=");
        path.push_str(&git::encode_component(branch));
    }
    parse_merge_requests(&get(server, &path)?)
}

pub fn branches(server: &RemoteProject, id: u64) -> Result<Vec<String>, String> {
    let body = get(
        server,
        &format!("/projects/{id}/repository/branches?per_page=100"),
    )?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|_| "GitLab returned branches that are not JSON".to_owned())?;
    let Some(items) = value.as_array() else {
        return Err(gitlab_message(&value)
            .unwrap_or_else(|| "GitLab returned branches that are not a list".into()));
    };
    Ok(items
        .iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect())
}

pub fn create_merge_request(
    server: &RemoteProject,
    id: u64,
    source: &str,
    target: &str,
    title: &str,
    description: &str,
    draft: bool,
) -> Result<MergeRequest, String> {
    let body = serde_json::json!({
        "source_branch": source,
        "target_branch": target,
        "title": title,
        "description": description,
        "draft": draft,
    })
    .to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests"),
        Some(body.into_bytes()),
    )?;
    parse_one_merge_request(&value)
        .ok_or_else(|| "GitLab did not return the merge request".to_owned())
}

pub fn approve(server: &RemoteProject, id: u64, iid: u64) -> Result<(), String> {
    let _ = send(
        server,
        "POST",
        &format!("/projects/{id}/merge_requests/{iid}/approve"),
        None,
    )?;
    Ok(())
}

pub fn merge(server: &RemoteProject, id: u64, iid: u64) -> Result<(), String> {
    let _ = send(
        server,
        "PUT",
        &format!("/projects/{id}/merge_requests/{iid}/merge"),
        None,
    )?;
    Ok(())
}

pub fn issues(server: &RemoteProject, id: u64) -> Result<Vec<Issue>, String> {
    parse_issues(&get(
        server,
        &format!("/projects/{id}/issues?state=opened&per_page=50"),
    )?)
}

pub fn create_issue(server: &RemoteProject, id: u64, title: &str) -> Result<Issue, String> {
    let body = serde_json::json!({ "title": title }).to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/issues"),
        Some(body.into_bytes()),
    )?;
    parse_one_issue(&value).ok_or_else(|| "GitLab did not return the issue".to_owned())
}

pub fn pipelines(server: &RemoteProject, id: u64) -> Result<Vec<Pipeline>, String> {
    parse_pipelines(&get(
        server,
        &format!("/projects/{id}/pipelines?per_page=20"),
    )?)
}

pub fn create_snippet(
    server: &RemoteProject,
    id: u64,
    title: &str,
    file_name: &str,
    content: &str,
) -> Result<String, String> {
    let body = serde_json::json!({
        "title": title,
        "visibility": "private",
        "files": [{ "file_path": file_name, "content": content }]
    })
    .to_string();
    let value = send(
        server,
        "POST",
        &format!("/projects/{id}/snippets"),
        Some(body.into_bytes()),
    )?;
    value
        .get("web_url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "GitLab did not return the snippet URL".to_owned())
}

pub fn create_project(
    server: &RemoteProject,
    name: &str,
    visibility: &str,
) -> Result<String, String> {
    let body = serde_json::json!({ "name": name, "visibility": visibility }).to_string();
    let value = send(server, "POST", "/projects", Some(body.into_bytes()))?;
    value
        .get("http_url_to_repo")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "GitLab did not return the new project's URL".to_owned())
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

fn parse_one_merge_request(value: &Value) -> Option<MergeRequest> {
    Some(MergeRequest {
        iid: value.get("iid")?.as_u64()?,
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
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
        draft: value.get("draft").and_then(Value::as_bool).unwrap_or(false),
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
        web_url: value
            .get("web_url")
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
    Ok(items
        .iter()
        .filter_map(|value| {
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
                web_url: value
                    .get("web_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect())
}

fn get(server: &RemoteProject, path: &str) -> Result<String, String> {
    let (status, body) = call(server, "GET", path, None)?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &body));
    }
    Ok(body)
}

fn send(
    server: &RemoteProject,
    method: &str,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<Value, String> {
    let (status, text) = call(server, method, path, body)?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &text));
    }
    serde_json::from_str(&text)
        .map_err(|_| "GitLab returned a response that is not JSON".to_owned())
}

fn call(
    server: &RemoteProject,
    method: &str,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<(u16, String), String> {
    if !token_ready() {
        return Err("Enter a GitLab personal access token in Settings › Plugins › GitLab.".into());
    }
    let request = HttpRequest {
        method: method.into(),
        url: format!("{}/api/v4{path}", server.web),
        headers: vec![
            ("PRIVATE-TOKEN".into(), TOKEN.into()),
            ("Content-Type".into(), "application/json".into()),
        ],
        body,
        timeout_ms: Some(20_000),
    };
    let response = host::fetch(&request).map_err(|e| e.to_string())?;
    Ok((response.status, response.text()))
}

fn http_error(status: u16, body: &str) -> String {
    if status == 401 {
        return "GitLab rejected the access token. It needs the api and read_user scopes.".into();
    }
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = gitlab_message(&value) {
            return format!("GitLab returned {status}: {message}");
        }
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
    fn reads_merge_requests_issues_and_pipelines() {
        let mrs = parse_merge_requests(r#"[{"iid":7,"title":"Fix","source_branch":"fix","target_branch":"main","web_url":"https://gitlab.example.com/acme/app/-/merge_requests/7","draft":true}]"#).unwrap();
        assert_eq!(mrs[0].iid, 7);
        assert!(mrs[0].draft);
        let issues = parse_issues(r#"[{"iid":3,"title":"Bug","web_url":"https://gitlab.example.com/acme/app/-/issues/3"}]"#).unwrap();
        assert_eq!(issues[0].iid, 3);
        let pipes = parse_pipelines(r#"[{"id":9,"status":"success","ref":"main","web_url":"https://gitlab.example.com/acme/app/-/pipelines/9"}]"#).unwrap();
        assert_eq!(pipes[0].status, "success");
    }
}
