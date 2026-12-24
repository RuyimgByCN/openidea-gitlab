//! Inline merge-request diff review (API 1.24 / 1.25), Pending Review (Draft Notes),
//! Viewed file marks, Next/Prev unresolved thread navigation, and native change-review view.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use openidea_plugin::{
    DiffReview, DiffReviewAction, DiffReviewEvent, Error, FileDiff, ReviewComment, ReviewSide,
    ReviewThread, host,
};

use crate::accounts::ResolvedServer;
use crate::api::{self, DiffRefs, Discussion, DraftNote, MrChange};

pub const MR_CHANGES_VIEW: &str = "mr-changes";

#[derive(Clone, Debug)]
pub struct ActiveMrReview {
    pub server: ResolvedServer,
    pub project_id: u64,
    pub mr_iid: u64,
    #[allow(dead_code)]
    pub mr_title: String,
    pub diff_refs: Option<DiffRefs>,
    pub changes: Vec<MrChange>,
    pub discussions: Vec<Discussion>,
    pub draft_notes: Vec<DraftNote>,
    pub pending_review: bool,
    pub viewed_files: HashSet<String>,
    pub thread_cursor: Option<usize>,
    pub file_cache: HashMap<(String, String), Option<String>>,
}

impl ActiveMrReview {
    pub fn head_sha(&self) -> &str {
        self.diff_refs
            .as_ref()
            .map(|r| r.head_sha.as_str())
            .unwrap_or("head")
    }

    pub fn viewed_storage_key(&self) -> String {
        format!(
            "viewed:{}:{}:{}",
            self.project_id,
            self.mr_iid,
            self.head_sha()
        )
    }

    pub fn load_viewed(&mut self) {
        if let Ok(Some(raw)) = host::storage::get(&self.viewed_storage_key())
            && let Ok(list) = serde_json::from_str::<Vec<String>>(&raw)
        {
            self.viewed_files = list.into_iter().collect();
        }
    }

    #[allow(dead_code)]
    pub fn save_viewed(&self) {
        let list: Vec<&String> = self.viewed_files.iter().collect();
        if let Ok(raw) = serde_json::to_string(&list) {
            let _ = host::storage::set(&self.viewed_storage_key(), &raw);
        }
    }
}

thread_local! {
    static ACTIVE_REVIEW: RefCell<Option<ActiveMrReview>> = const { RefCell::new(None) };
}

pub fn set_active_review(mut review: ActiveMrReview) {
    if review.viewed_files.is_empty() {
        review.load_viewed();
    }
    ACTIVE_REVIEW.with(|slot| *slot.borrow_mut() = Some(review));
}

pub fn active_review_snapshot() -> Option<ActiveMrReview> {
    ACTIVE_REVIEW.with(|slot| slot.borrow().clone())
}

pub fn clear_active_review() {
    ACTIVE_REVIEW.with(|slot| *slot.borrow_mut() = None);
}

pub fn toggle_pending_mode() -> Option<bool> {
    ACTIVE_REVIEW.with(|slot| {
        let mut guard = slot.borrow_mut();
        let review = guard.as_mut()?;
        review.pending_review = !review.pending_review;
        Some(review.pending_review)
    })
}

#[allow(dead_code)]
pub fn mark_viewed_all(viewed: bool) -> bool {
    ACTIVE_REVIEW.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(review) = guard.as_mut() else {
            return false;
        };
        if viewed {
            for c in &review.changes {
                review.viewed_files.insert(c.display_path().to_owned());
            }
        } else {
            review.viewed_files.clear();
        }
        review.save_viewed();
        true
    })
}

#[allow(dead_code)]
pub fn toggle_file_viewed(path: &str) -> Option<bool> {
    ACTIVE_REVIEW.with(|slot| {
        let mut guard = slot.borrow_mut();
        let review = guard.as_mut()?;
        let now = if review.viewed_files.contains(path) {
            review.viewed_files.remove(path);
            false
        } else {
            review.viewed_files.insert(path.to_owned());
            true
        };
        review.save_viewed();
        Some(now)
    })
}

/// Stable diff-review key identifying `(project_id, mr_iid, head_sha)`.
pub fn review_key(project_id: u64, mr_iid: u64, head_sha: &str) -> String {
    format!("gitlab-mr:{project_id}:{mr_iid}:{head_sha}")
}

/// Converts GitLab MR discussions + pending draft notes anchored on `change` into `DiffReview`.
pub fn discussions_for_file(
    discussions: &[Discussion],
    draft_notes: &[DraftNote],
    change: &MrChange,
) -> DiffReview {
    let mut threads = Vec::new();
    for disc in discussions {
        let Some(first) = disc.notes.first() else {
            continue;
        };
        let Some(pos) = &first.position else {
            continue;
        };
        let matches_new = pos
            .new_path
            .as_deref()
            .is_some_and(|p| p == change.new_path && !change.new_path.is_empty());
        let matches_old = pos
            .old_path
            .as_deref()
            .is_some_and(|p| p == change.old_path && !change.old_path.is_empty());
        if !matches_new && !matches_old {
            continue;
        }
        let (side, line_1based) = if let Some(line) = pos.new_line {
            (ReviewSide::Right, line)
        } else if let Some(line) = pos.old_line {
            (ReviewSide::Left, line)
        } else {
            continue;
        };
        let zero_based = line_1based.saturating_sub(1);
        let comments: Vec<ReviewComment> = disc
            .notes
            .iter()
            .filter(|n| !n.system)
            .map(|n| ReviewComment {
                author: n.author.clone(),
                body: n.body.clone(),
                date: short_date(&n.created_at),
            })
            .collect();
        if comments.is_empty() {
            continue;
        }
        let resolvable = disc.notes.iter().any(|n| n.resolvable);
        let resolved = resolvable && disc.notes.iter().filter(|n| n.resolvable).all(|n| n.resolved);
        threads.push(ReviewThread {
            id: disc.id.clone(),
            side,
            start: zero_based,
            end: zero_based,
            resolved,
            can_reply: true,
            can_resolve: resolvable,
            comments,
        });
    }
    for draft in draft_notes {
        let Some(pos) = &draft.position else {
            continue;
        };
        let matches_new = pos
            .new_path
            .as_deref()
            .is_some_and(|p| p == change.new_path && !change.new_path.is_empty());
        let matches_old = pos
            .old_path
            .as_deref()
            .is_some_and(|p| p == change.old_path && !change.old_path.is_empty());
        if !matches_new && !matches_old {
            continue;
        }
        let (side, line_1based) = if let Some(line) = pos.new_line {
            (ReviewSide::Right, line)
        } else if let Some(line) = pos.old_line {
            (ReviewSide::Left, line)
        } else {
            continue;
        };
        let zero_based = line_1based.saturating_sub(1);
        threads.push(ReviewThread {
            id: format!("draft:{}", draft.id),
            side,
            start: zero_based,
            end: zero_based,
            resolved: false,
            can_reply: false,
            can_resolve: false,
            comments: vec![ReviewComment {
                author: "Pending review".into(),
                body: draft.note.clone(),
                date: "draft".into(),
            }],
        });
    }
    DiffReview {
        can_comment: true,
        threads,
    }
}

#[allow(dead_code)]
pub fn comment_count_for_file(discussions: &[Discussion], change: &MrChange) -> usize {
    discussions_for_file(discussions, &[], change)
        .threads
        .iter()
        .filter(|t| !t.resolved)
        .count()
}

/// Lists all unresolved diff threads across the active MR in deterministic `(path, line)` order.
pub fn unresolved_thread_targets(review: &ActiveMrReview) -> Vec<(String, u32, ReviewSide)> {
    let mut targets = Vec::new();
    for change in &review.changes {
        let path = change.display_path().to_owned();
        let dr = discussions_for_file(&review.discussions, &[], change);
        for thread in dr.threads {
            if !thread.resolved {
                targets.push((path.clone(), thread.start, thread.side));
            }
        }
    }
    targets
}

/// Steps to the next or previous unresolved thread and opens it in `open_review_diff_at`.
pub fn step_unresolved_thread(forward: bool) -> Result<(String, u32, usize, usize), Error> {
    let mut review = active_review_snapshot().ok_or_else(|| {
        Error::from("No active MR review. Open a merge request review first.")
    })?;
    let targets = unresolved_thread_targets(&review);
    if targets.is_empty() {
        return Err(Error::from("No unresolved review threads in this merge request."));
    }
    let total = targets.len();
    let next_idx = match review.thread_cursor {
        None => {
            if forward {
                0
            } else {
                total - 1
            }
        }
        Some(cur) => {
            if forward {
                (cur + 1) % total
            } else if cur == 0 {
                total - 1
            } else {
                cur - 1
            }
        }
    };
    let (path, line, side) = targets[next_idx].clone();
    open_change_in_review_diff(&mut review, &path, Some((line, side)))?;
    review.thread_cursor = Some(next_idx);
    set_active_review(review);
    Ok((path, line + 1, next_idx + 1, total))
}

/// Applies a GitLab suggestion block to `file_text` at 1-based `line_1based` (`-above +below`).
pub fn apply_suggestion_to_text(
    file_text: &str,
    line_1based: u32,
    above: u32,
    below: u32,
    replacement: &str,
) -> Option<String> {
    let mut lines: Vec<&str> = file_text.split('\n').collect();
    let trailing_newline = file_text.ends_with('\n');
    if trailing_newline && lines.last() == Some(&"") {
        lines.pop();
    }
    let center = line_1based.checked_sub(1)? as usize;
    if center >= lines.len() {
        return None;
    }
    let start = center.saturating_sub(above as usize);
    let end = (center + below as usize).min(lines.len() - 1);
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for line in &lines[..start] {
        out.push((*line).to_owned());
    }
    if !replacement.is_empty() {
        for line in replacement.split('\n') {
            out.push(line.to_owned());
        }
    }
    for line in &lines[end + 1..] {
        out.push((*line).to_owned());
    }
    let mut joined = out.join("\n");
    if trailing_newline {
        joined.push('\n');
    }
    Some(joined)
}

pub fn load_file_diff(review: &mut ActiveMrReview, change: &MrChange) -> Result<FileDiff, Error> {
    let refs = review
        .diff_refs
        .as_ref()
        .ok_or_else(|| Error::from("GitLab did not return diff_refs for this merge request."))?;
    let left = if change.new_file {
        None
    } else {
        fetch_cached(
            &review.server,
            review.project_id,
            &change.old_path,
            &refs.base_sha,
            &mut review.file_cache,
        )?
    };
    let right = if change.deleted_file {
        None
    } else {
        fetch_cached(
            &review.server,
            review.project_id,
            &change.new_path,
            &refs.head_sha,
            &mut review.file_cache,
        )?
    };
    let left_label = Some(format!("base ({})", short_sha(&refs.base_sha)));
    let right_label = Some(format!(
        "!{} ({})",
        review.mr_iid,
        short_sha(&refs.head_sha)
    ));
    let title = Some(format!("!{} · {}", review.mr_iid, change.display_path()));
    Ok(FileDiff {
        left,
        right,
        left_label,
        right_label,
        title,
    })
}

fn fetch_cached(
    server: &ResolvedServer,
    project_id: u64,
    path: &str,
    git_ref: &str,
    cache: &mut HashMap<(String, String), Option<String>>,
) -> Result<Option<String>, Error> {
    let key = (path.to_owned(), git_ref.to_owned());
    if let Some(hit) = cache.get(&key) {
        return Ok(hit.clone());
    }
    let content = api::file_raw(server, project_id, path, git_ref).map_err(Error::from)?;
    cache.insert(key, content.clone());
    Ok(content)
}

/// Opens a changed file in the native review diff viewer, optionally scrolled to a line.
pub fn open_change_in_review_diff(
    review: &mut ActiveMrReview,
    change_path: &str,
    scroll_to: Option<(u32, ReviewSide)>,
) -> Result<(), Error> {
    let change = review
        .changes
        .iter()
        .find(|c| c.display_path() == change_path || c.old_path == change_path)
        .cloned()
        .ok_or_else(|| Error::NotFound(format!("file {change_path} in MR !{}", review.mr_iid)))?;
    let diff = load_file_diff(review, &change)?;
    let diff_review = discussions_for_file(&review.discussions, &review.draft_notes, &change);
    let key = review_key(review.project_id, review.mr_iid, review.head_sha());
    let path = change.display_path();
    match scroll_to {
        Some((line, side)) => host::open_review_diff_at(&diff, &key, path, &diff_review, line, side),
        None => host::open_review_diff(&diff, &key, path, &diff_review),
    }
}

/// Handles `diff-review-action` events (inline comment, reply, resolve/unresolve) from the IDE.
pub fn handle_diff_review_event(event: &DiffReviewEvent) {
    let result = process_diff_review_event(event);
    match result {
        Ok(updated) => {
            let _ = host::reply_diff_review(&event.request_id, Ok(&updated));
            host::refresh_view(MR_CHANGES_VIEW);
        }
        Err(message) => {
            let _ = host::reply_diff_review(&event.request_id, Err(&message));
        }
    }
}

fn process_diff_review_event(event: &DiffReviewEvent) -> Result<DiffReview, String> {
    let Some(mut review) = active_review_snapshot() else {
        return Err("No active GitLab merge request review session.".into());
    };
    let expected_key = review_key(review.project_id, review.mr_iid, review.head_sha());
    if event.key != expected_key {
        return Err("This diff belongs to an older merge request revision. Refresh the review.".into());
    }
    let change = review
        .changes
        .iter()
        .find(|c| c.display_path() == event.path || c.old_path == event.path)
        .cloned()
        .ok_or_else(|| format!("File {} is not in MR !{}.", event.path, review.mr_iid))?;
    match &event.action {
        DiffReviewAction::Comment { side, end, body, .. } => {
            let refs = review
                .diff_refs
                .as_ref()
                .ok_or_else(|| "Missing diff_refs for merge request.".to_owned())?;
            let line = end.saturating_add(1);
            let (old_line, new_line) = match side {
                ReviewSide::Left => (Some(line), None),
                ReviewSide::Right => (None, Some(line)),
            };
            let old_path = if change.old_path.is_empty() {
                change.new_path.as_str()
            } else {
                change.old_path.as_str()
            };
            let new_path = if change.new_path.is_empty() {
                change.old_path.as_str()
            } else {
                change.new_path.as_str()
            };
            if review.pending_review {
                api::create_draft_note(
                    &review.server,
                    review.project_id,
                    review.mr_iid,
                    body,
                    Some(refs),
                    Some(old_path),
                    Some(new_path),
                    old_line,
                    new_line,
                )?;
            } else {
                api::create_mr_diff_discussion(
                    &review.server,
                    review.project_id,
                    review.mr_iid,
                    refs,
                    old_path,
                    new_path,
                    old_line,
                    new_line,
                    body,
                )?;
            }
        }
        DiffReviewAction::Reply { thread, body } => {
            api::reply_mr_discussion(
                &review.server,
                review.project_id,
                review.mr_iid,
                thread,
                body,
            )?;
        }
        DiffReviewAction::SetResolved { thread, resolved } => {
            api::resolve_mr_discussion(
                &review.server,
                review.project_id,
                review.mr_iid,
                thread,
                *resolved,
            )?;
        }
    }
    let updated_discussions =
        api::mr_discussions(&review.server, review.project_id, review.mr_iid)?;
    let updated_drafts =
        api::list_draft_notes(&review.server, review.project_id, review.mr_iid).unwrap_or_default();
    let diff_review = discussions_for_file(&updated_discussions, &updated_drafts, &change);
    review.discussions = updated_discussions;
    review.draft_notes = updated_drafts;
    set_active_review(review);
    Ok(diff_review)
}

/// Builds directory groups for a list of MR changes (parent before child).
#[allow(dead_code)]
pub fn directory_groups(changes: &[MrChange]) -> BTreeMap<String, Vec<usize>> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, change) in changes.iter().enumerate() {
        let path = change.display_path();
        let dir = path
            .rsplit_once('/')
            .map(|(d, _)| d.to_owned())
            .unwrap_or_default();
        groups.entry(dir).or_default().push(idx);
    }
    groups
}

fn short_sha(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

fn short_date(iso: &str) -> String {
    iso.get(..10).unwrap_or(iso).to_owned()
}

/// Native `change-review` world export (API 1.24) for the `mr-changes` view on wasm32.
#[cfg(target_arch = "wasm32")]
mod wasm_review {
    use std::cell::{Cell, RefCell};

    use openidea_plugin::change_review::*;

    use super::{
        ACTIVE_REVIEW, MR_CHANGES_VIEW, comment_count_for_file, directory_groups, load_file_diff,
        mark_viewed_all, open_change_in_review_diff, toggle_file_viewed, toggle_pending_mode,
    };
    use crate::Gitlab;
    use crate::api;

    #[derive(Default)]
    pub struct MrReviewPane {
        flat: Cell<bool>,
        collapsed: RefCell<std::collections::HashSet<String>>,
        selected_file: RefCell<Option<String>>,
    }

    impl Guest for Gitlab {
        type ReviewView = MrReviewPane;

        fn open(view: String, _: &Invocation) -> Result<Option<ReviewView>, Error> {
            Ok((view == MR_CHANGES_VIEW).then(|| ReviewView::new(MrReviewPane::default())))
        }
    }

    impl MrReviewPane {
        fn file_key(path: &str) -> String {
            format!("file:{path}")
        }

        fn comparison_key(mr_iid: u64, head_sha: &str, path: &str) -> String {
            format!("mr:{mr_iid}:{head_sha}:{path}")
        }

        fn file_detail(review: &super::ActiveMrReview, change: &api::MrChange, include_dir: bool) -> Option<String> {
            let path = change.display_path();
            let mut parts = Vec::new();
            if review.viewed_files.contains(path) {
                parts.push("✓ viewed".to_owned());
            }
            let (added, removed) = change.line_stats();
            if added > 0 || removed > 0 {
                parts.push(format!("+{added} −{removed}"));
            }
            let unresolved = comment_count_for_file(&review.discussions, change);
            if unresolved > 0 {
                parts.push(format!("{unresolved} unresolved"));
            }
            if include_dir && let Some((dir, _)) = path.rsplit_once('/') {
                parts.push(dir.to_owned());
            }
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
    }

    impl GuestReviewView for MrReviewPane {
        fn render(&self, _: &Invocation) -> Result<Review, Error> {
            let Some(review) = ACTIVE_REVIEW.with(|slot| slot.borrow().clone()) else {
                return Ok(Review {
                    rows: Vec::new(),
                    grouping: if self.flat.get() { "flat" } else { "directory" }.into(),
                    toolbar: vec![Button {
                        id: "refresh".into(),
                        label: "Refresh".into(),
                        icon: Some("refresh".into()),
                        enabled: false,
                    }],
                    status: Some("Select a merge request and choose Review Changes.".into()),
                });
            };
            let head = review.head_sha().to_owned();
            let mut rows = Vec::new();
            let collapsed = self.collapsed.borrow();
            if self.flat.get() {
                for change in &review.changes {
                    let path = change.display_path();
                    let label = path.rsplit_once('/').map(|(_, f)| f).unwrap_or(path);
                    rows.push(Row::File(File {
                        item: TreeItem {
                            key: Self::file_key(path),
                            parent: None,
                            label: label.into(),
                            icon: None,
                            detail: Self::file_detail(&review, change, true),
                            expandable: false,
                            expanded: false,
                        },
                        file_name: path.into(),
                        status: change.status().into(),
                        comparison_key: Self::comparison_key(review.mr_iid, &head, path),
                    }));
                }
            } else {
                for (dir, indices) in directory_groups(&review.changes) {
                    let parent_key = if dir.is_empty() {
                        None
                    } else {
                        let key = format!("dir:{dir}");
                        let is_collapsed = collapsed.contains(&key);
                        rows.push(Row::Group(TreeItem {
                            key: key.clone(),
                            parent: None,
                            label: dir.clone(),
                            icon: Some("folder".into()),
                            detail: None,
                            expandable: true,
                            expanded: !is_collapsed,
                        }));
                        Some(key)
                    };
                    for idx in indices {
                        let change = &review.changes[idx];
                        let path = change.display_path();
                        let label = path.rsplit_once('/').map(|(_, f)| f).unwrap_or(path);
                        rows.push(Row::File(File {
                            item: TreeItem {
                                key: Self::file_key(path),
                                parent: parent_key.clone(),
                                label: label.into(),
                                icon: None,
                                detail: Self::file_detail(&review, change, false),
                                expandable: false,
                                expanded: false,
                            },
                            file_name: path.into(),
                            status: change.status().into(),
                            comparison_key: Self::comparison_key(review.mr_iid, &head, path),
                        }));
                    }
                }
            }
            let viewed_count = review.viewed_files.len();
            let pending_label = if review.pending_review {
                format!("Pending ON ({})", review.draft_notes.len())
            } else {
                "Pending OFF".into()
            };
            Ok(Review {
                rows,
                grouping: if self.flat.get() { "flat" } else { "directory" }.into(),
                toolbar: vec![
                    Button {
                        id: "refresh".into(),
                        label: "Refresh".into(),
                        icon: Some("refresh".into()),
                        enabled: true,
                    },
                    Button {
                        id: "toggle-viewed".into(),
                        label: "Toggle Viewed".into(),
                        icon: Some("check".into()),
                        enabled: self.selected_file.borrow().is_some(),
                    },
                    Button {
                        id: "mark-all-viewed".into(),
                        label: "All Viewed".into(),
                        icon: None,
                        enabled: true,
                    },
                    Button {
                        id: "toggle-pending".into(),
                        label: pending_label,
                        icon: None,
                        enabled: true,
                    },
                ],
                status: Some(format!(
                    "!{} {} ({viewed_count}/{} viewed)",
                    review.mr_iid,
                    review.mr_title,
                    review.changes.len()
                )),
            })
        }

        fn handle(&self, event: Event, _: &Invocation) -> Result<(), Error> {
            match event {
                Event::Tree(ViewEvent::Activate(key)) => {
                    let Some(path) = key.strip_prefix("file:") else {
                        return Ok(());
                    };
                    *self.selected_file.borrow_mut() = Some(path.to_owned());
                    let mut review = ACTIVE_REVIEW
                        .with(|slot| slot.borrow().clone())
                        .ok_or_else(|| Error::NotFound("no active MR review".into()))?;
                    open_change_in_review_diff(&mut review, path, None)
                        .map_err(|e| Error::Failed(e.to_string()))?;
                    ACTIVE_REVIEW.with(|slot| *slot.borrow_mut() = Some(review));
                }
                Event::Tree(ViewEvent::Select(key)) => {
                    *self.selected_file.borrow_mut() =
                        key.strip_prefix("file:").map(str::to_owned);
                }
                Event::Tree(ViewEvent::Button(id)) if id == "refresh" => {
                    if let Some(mut review) = ACTIVE_REVIEW.with(|slot| slot.borrow().clone()) {
                        let (refs, changes) =
                            api::mr_changes(&review.server, review.project_id, review.mr_iid)
                                .map_err(Error::Failed)?;
                        let discussions =
                            api::mr_discussions(&review.server, review.project_id, review.mr_iid)
                                .map_err(Error::Failed)?;
                        let draft_notes = api::list_draft_notes(
                            &review.server,
                            review.project_id,
                            review.mr_iid,
                        )
                        .unwrap_or_default();
                        review.diff_refs = refs;
                        review.changes = changes;
                        review.discussions = discussions;
                        review.draft_notes = draft_notes;
                        review.file_cache.clear();
                        review.load_viewed();
                        ACTIVE_REVIEW.with(|slot| *slot.borrow_mut() = Some(review));
                    }
                }
                Event::Tree(ViewEvent::Button(id)) if id == "toggle-viewed" => {
                    if let Some(path) = self.selected_file.borrow().as_deref() {
                        toggle_file_viewed(path);
                    }
                }
                Event::Tree(ViewEvent::Button(id)) if id == "mark-all-viewed" => {
                    mark_viewed_all(true);
                }
                Event::Tree(ViewEvent::Button(id)) if id == "toggle-pending" => {
                    toggle_pending_mode();
                }
                Event::Tree(ViewEvent::Collapse(key)) => {
                    self.collapsed.borrow_mut().insert(key);
                }
                Event::Tree(ViewEvent::Expand(key)) => {
                    self.collapsed.borrow_mut().remove(&key);
                }
                Event::CollapseAll => {
                    if let Some(review) = ACTIVE_REVIEW.with(|slot| slot.borrow().clone()) {
                        let mut c = self.collapsed.borrow_mut();
                        for dir in directory_groups(&review.changes).into_keys() {
                            if !dir.is_empty() {
                                c.insert(format!("dir:{dir}"));
                            }
                        }
                    }
                }
                Event::ExpandAll => {
                    self.collapsed.borrow_mut().clear();
                }
                Event::SetGrouping(mode) => self.flat.set(mode == "flat"),
                Event::Locate(comp_key) => {
                    let Some(review) = ACTIVE_REVIEW.with(|slot| slot.borrow().clone()) else {
                        return Err(Error::NotFound(comp_key));
                    };
                    let head = review.head_sha();
                    let found = review.changes.iter().find(|c| {
                        Self::comparison_key(review.mr_iid, head, c.display_path()) == comp_key
                    });
                    if let Some(change) = found {
                        if let Some((dir, _)) = change.display_path().rsplit_once('/') {
                            self.collapsed.borrow_mut().remove(&format!("dir:{dir}"));
                        }
                    } else {
                        return Err(Error::NotFound(comp_key));
                    }
                }
                Event::Other(_) => {}
                _ => return Err(Error::Invalid("unexpected review event".into())),
            }
            Ok(())
        }

        fn read_preview(&self, target: Target, _: &Invocation) -> Result<Preview, Error> {
            let Some(path) = target.row_key.strip_prefix("file:") else {
                return Err(Error::NotFound(target.row_key));
            };
            let mut review = ACTIVE_REVIEW
                .with(|slot| slot.borrow().clone())
                .ok_or_else(|| Error::NotFound("no active MR review".into()))?;
            let change = review
                .changes
                .iter()
                .find(|c| c.display_path() == path)
                .cloned()
                .ok_or_else(|| Error::NotFound(path.into()))?;
            let diff = load_file_diff(&mut review, &change)
                .map_err(|e| Error::Failed(e.to_string()))?;
            ACTIVE_REVIEW.with(|slot| *slot.borrow_mut() = Some(review));
            Ok(Preview {
                target,
                body: PreviewBody::Diff(
                    openidea_plugin::bindings::openidea::plugin::views::FileDiff {
                        left: diff.left,
                        right: diff.right,
                        left_label: diff.left_label,
                        right_label: diff.right_label,
                        title: diff.title,
                    },
                ),
            })
        }
    }

    openidea_plugin::change_review::export!(Gitlab with_types_in openidea_plugin::change_review);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_suggestion_block_to_file_lines() {
        let text = "line1\nline2\nline3\nline4\n";
        let updated = apply_suggestion_to_text(text, 2, 0, 1, "replacedA\nreplacedB").unwrap();
        assert_eq!(updated, "line1\nreplacedA\nreplacedB\nline4\n");
    }
}
