//! The REST API of GitHub, given in the shapes the panel draws: a pull
//! request is a `MergeRequest`, a run of GitHub Actions a `Pipeline`.

use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

/// The most pages of a list that are read (100 a page).
const MAX_PAGES: u32 = 10;
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The token is missing, wrong or expired.
    Unauthorized,
    /// What GitHub answered, with its status.
    Server(u16, String),
    /// The server was not reached, or its answer not read.
    Network(String),
}

impl Error {
    /// It may go away by itself: the server or the network, not the token.
    pub fn passes(&self) -> bool {
        match self {
            Error::Unauthorized => false,
            // GitHub says 403 too when it was asked too much.
            Error::Server(403, said) => said.contains("rate limit"),
            Error::Server(status, _) => *status >= 500 || *status == 429,
            Error::Network(_) => true,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unauthorized => write!(f, "{}", t!("gh.err_token")),
            Error::Server(status, said) => write!(f, "GitHub {status}: {said}"),
            Error::Network(why) => write!(f, "{}", t!("gh.err_network", why = why.as_str())),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct User {
    pub username: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Pipeline {
    pub id: u64,
    pub status: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub sha: String,
    pub web_url: String,
    pub created_at: String,
}

impl Pipeline {
    /// It can still change by itself.
    pub fn running(&self) -> bool {
        moving(&self.status)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub stage: String,
    pub status: String,
    pub duration: Option<f64>,
    pub allow_failure: bool,
    pub web_url: String,
}

/// What something else than GitHub Actions says of a commit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Check {
    pub name: String,
    pub status: String,
    pub web_url: String,
}

/// A pipeline, a job or a check with this status can still change by itself.
pub fn moving(status: &str) -> bool {
    matches!(
        status,
        "created" | "waiting_for_resource" | "preparing" | "pending" | "running"
    )
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub description: Option<String>,
    /// `opened`, `closed`, `merged` or `locked`.
    pub state: String,
    pub draft: bool,
    pub source_branch: String,
    pub target_branch: String,
    pub author: User,
    pub web_url: String,
    pub updated_at: String,
    /// The commit at the head of the source: a merge asks for this one.
    pub sha: Option<String>,
    pub has_conflicts: bool,
    /// Why it can or can't be merged (`mergeable`, `ci_must_pass`…).
    pub detailed_merge_status: Option<String>,
    pub user_notes_count: u64,
    pub head_pipeline: Option<Pipeline>,
    /// The source branch is of this repository (not of a fork).
    pub same_repository: bool,
    /// The commit of the target the pull request is made on.
    pub base_sha: Option<String>,
    /// Its name in the other API of GitHub (GraphQL).
    pub node_id: String,
    /// GitHub is working out whether it can be merged: it will say by itself.
    pub checking: bool,
    /// Who is still to read it, and its labels.
    pub reviewers: Vec<User>,
    pub labels: Vec<String>,
}

/// What someone said of a pull request last: yes, or changes to make.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    pub review: u64,
    pub user: String,
    pub approved: bool,
    /// The commit that was read.
    pub sha: String,
}

/// What a tag is published with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Release {
    pub id: u64,
    pub tag_name: String,
    pub name: String,
    pub description: String,
    pub released_at: String,
    pub draft: bool,
    pub prerelease: bool,
    pub web_url: String,
    /// The name and the address of each file.
    pub assets: Vec<(String, String)>,
}

/// What a release is written as.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewRelease {
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub prerelease: bool,
    /// The one it changes.
    pub known: Option<u64>,
}

impl MergeRequest {
    /// The commits its diff is between, when both are known: the one of the
    /// target, the one at its head.
    pub fn commits(&self) -> Option<(String, String)> {
        self.base_sha.clone().zip(self.sha.clone())
    }
}

/// A file of a merge request.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    /// The hunks, without the lines that name the file.
    pub diff: String,
    pub new_file: bool,
    pub renamed_file: bool,
    pub deleted_file: bool,
    /// The server left the diff out: it is too big.
    pub too_large: bool,
}

impl FileDiff {
    /// The folder it is in (empty: the top one).
    pub fn dir(&self) -> &str {
        self.new_path.rsplit_once('/').map_or("", |(dir, _)| dir)
    }

    pub fn name(&self) -> &str {
        self.new_path
            .rsplit_once('/')
            .map_or(&self.new_path, |(_, name)| name)
    }

    /// The server gave no diff though the text of the file changed.
    pub fn left_out(&self) -> bool {
        self.diff.is_empty() && self.too_large
    }

    /// The line is among those of the diff GitHub has: only these take a
    /// comment. Not known when the diff was left out.
    pub fn has_line(&self, old: Option<u64>, new: Option<u64>) -> bool {
        if self.diff.is_empty() {
            return true;
        }
        let (mut at_old, mut at_new) = (0u64, 0u64);
        for line in self.diff.lines() {
            if let Some(hunk) = line.strip_prefix("@@ -") {
                let start = |side: &str| {
                    let number = side.split([',', ' ']).next().unwrap_or_default();
                    number.parse::<u64>().unwrap_or(0)
                };
                let (left, right) = hunk.split_once(" +").unwrap_or((hunk, ""));
                (at_old, at_new) = (start(left), start(right));
                continue;
            }
            let (left, right) = match line.as_bytes().first() {
                Some(b'+') => (None, Some(at_new)),
                Some(b'-') => (Some(at_old), None),
                Some(b'\\') => continue,
                _ => (Some(at_old), Some(at_new)),
            };
            if (new.is_some() && new == right) || (new.is_none() && old.is_some() && old == left) {
                return true;
            }
            at_old += u64::from(left.is_some());
            at_new += u64::from(right.is_some());
        }
        false
    }

    /// The diff as `git diff` writes it, which is what the editor draws.
    pub fn patch(&self) -> String {
        let (old, new) = (&self.old_path, &self.new_path);
        let mut out = format!("diff --git a/{old} b/{new}\n");
        if self.new_file {
            out.push_str("new file mode 100644\n");
        }
        if self.deleted_file {
            out.push_str("deleted file mode 100644\n");
        }
        if self.renamed_file {
            out.push_str(&format!("rename from {old}\nrename to {new}\n"));
        }
        if !self.diff.is_empty() {
            let from = if self.new_file {
                "/dev/null".to_string()
            } else {
                format!("a/{old}")
            };
            let to = if self.deleted_file {
                "/dev/null".to_string()
            } else {
                format!("b/{new}")
            };
            out.push_str(&format!("--- {from}\n+++ {to}\n{}", self.diff));
            if !self.diff.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Position {
    pub new_path: Option<String>,
    pub old_path: Option<String>,
    pub new_line: Option<u64>,
    pub old_line: Option<u64>,
    /// Said of a diff that changed since: the line is another one.
    pub outdated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Note {
    pub id: u64,
    pub body: String,
    pub author: User,
    pub created_at: String,
    /// Said by GitHub itself ("added 1 commit").
    pub system: bool,
    pub resolvable: bool,
    pub resolved: bool,
    /// The line of the diff it is about, if any.
    pub position: Option<Position>,
}

/// A thread of comments.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Discussion {
    pub id: String,
    /// Its name in GraphQL, which resolves it.
    pub node: String,
    pub notes: Vec<Note>,
}

impl Discussion {
    /// What people said (not GitHub's own lines).
    pub fn said(&self) -> bool {
        self.notes.iter().any(|n| !n.system)
    }
    pub fn resolvable(&self) -> bool {
        self.notes.iter().any(|n| n.resolvable)
    }
    pub fn resolved(&self) -> bool {
        self.resolvable() && self.notes.iter().all(|n| !n.resolvable || n.resolved)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Commit {
    pub short_id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Tag {
    pub name: String,
    pub message: Option<String>,
    pub protected: bool,
    pub commit: Commit,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Branch {
    pub name: String,
    pub default: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectInfo {
    pub default_branch: Option<String>,
    /// How its pull requests can be merged, among `METHODS`.
    pub methods: Vec<&'static str>,
    /// GitHub deletes the branches merged by itself.
    pub deletes_branches: bool,
    /// The repository this one is a fork of.
    pub parent: Option<String>,
}

/// The ways to merge, in the order they are proposed.
pub const METHODS: [&str; 3] = ["merge", "squash", "rebase"];

/// A workflow of GitHub Actions.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Workflow {
    pub id: u64,
    pub name: String,
    pub state: String,
    pub path: String,
    /// What it asks for when it is started by hand.
    #[serde(skip)]
    pub inputs: Vec<Input>,
}

/// A value a workflow asks for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Input {
    pub name: String,
    pub about: String,
    pub required: bool,
    pub value: String,
    pub kind: InputKind,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum InputKind {
    #[default]
    Text,
    Yes,
    Choice(Vec<String>),
}

/// What a workflow asks for when it is started by hand, read in its file;
/// none if it can't be (no `workflow_dispatch`).
pub fn inputs_of(file: &str) -> Option<Vec<Input>> {
    use serde_yaml::Value as Yaml;
    let plain = |v: &Yaml| match v {
        Yaml::String(s) => s.clone(),
        Yaml::Bool(b) => b.to_string(),
        Yaml::Number(n) => n.to_string(),
        _ => String::new(),
    };
    let file: Yaml = serde_yaml::from_str(file).ok()?;
    let named = "workflow_dispatch";
    let dispatch = match file.get("on")? {
        Yaml::String(event) => return (event == named).then(Vec::new),
        Yaml::Sequence(events) => {
            let found = events.iter().any(|e| e.as_str() == Some(named));
            return found.then(Vec::new);
        }
        events => events.get(named)?,
    };
    let Some(inputs) = dispatch.get("inputs").and_then(Yaml::as_mapping) else {
        return Some(Vec::new());
    };
    let found = inputs.iter().map(|(name, about)| {
        let field = |key: &str| about.get(key).map(plain).unwrap_or_default();
        let options: Vec<String> = about
            .get("options")
            .and_then(Yaml::as_sequence)
            .map(|all| all.iter().map(plain).collect())
            .unwrap_or_default();
        let kind = match field("type").as_str() {
            "boolean" => InputKind::Yes,
            "choice" => InputKind::Choice(options),
            _ => InputKind::Text,
        };
        let mut value = field("default");
        match &kind {
            // As GitHub does: the first one, and no.
            InputKind::Choice(all) if value.is_empty() => {
                value = all.first().cloned().unwrap_or_default();
            }
            InputKind::Yes if value.is_empty() => value = "false".into(),
            _ => {}
        }
        Input {
            name: plain(name),
            about: field("description"),
            required: field("required") == "true",
            value,
            kind,
        }
    });
    Some(found.collect())
}

/// A merge request to make.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewMergeRequest {
    /// The repository the source branch is of (empty: the one on show).
    pub from: String,
    pub source: String,
    pub target: String,
    pub title: String,
    pub description: String,
    pub draft: bool,
    pub reviewers: Vec<User>,
    pub labels: Vec<String>,
}

/// What is changed in a pull request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Edited {
    pub title: String,
    pub description: String,
    pub target: String,
    pub reviewers: Vec<User>,
    pub labels: Vec<String>,
}

/// Which pull requests are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    /// `opened`, `merged`, `closed` or `all`.
    pub state: String,
    /// Only those I made, or those I am to read.
    pub mine: bool,
    pub review: bool,
    /// Words, or a number.
    pub search: String,
    /// How many pages of 100.
    pub pages: u32,
}

/// The line of a file a comment is about: its numbers in the two versions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub old_path: String,
    pub new_path: String,
    pub old: Option<u64>,
    pub new: Option<u64>,
}

/// How a merge request is merged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeOptions {
    /// One of `METHODS`.
    pub method: String,
    pub remove_source: bool,
}

/// A part of an address (`/` stays: names of branches and tags have some).
pub fn encode(part: &str) -> String {
    let mut out = String::new();
    for b in part.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn text_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

fn user_of(value: &Value) -> User {
    User {
        username: text_of(value, "login"),
        name: text_of(value, "name"),
    }
}

fn request_of(v: &Value) -> MergeRequest {
    // The last one: as a search gives it.
    let merged = v["merged"].as_bool() == Some(true)
        || v["merged_at"].is_string()
        || v["pull_request"]["merged_at"].is_string();
    let state = if merged {
        "merged"
    } else if v["state"] == "closed" {
        "closed"
    } else {
        "opened"
    };
    MergeRequest {
        iid: v["number"].as_u64().unwrap_or(0),
        title: text_of(v, "title"),
        description: v["body"].as_str().map(str::to_string),
        state: state.to_string(),
        draft: v["draft"].as_bool() == Some(true),
        source_branch: text_of(&v["head"], "ref"),
        target_branch: text_of(&v["base"], "ref"),
        author: user_of(&v["user"]),
        web_url: text_of(v, "html_url"),
        updated_at: text_of(v, "updated_at"),
        sha: v["head"]["sha"].as_str().map(str::to_string),
        base_sha: v["base"]["sha"].as_str().map(str::to_string),
        // Not known until GitHub has worked it out (null).
        has_conflicts: v["mergeable"].as_bool() == Some(false),
        detailed_merge_status: v["mergeable_state"].as_str().map(str::to_string),
        user_notes_count: v["comments"].as_u64().unwrap_or(0)
            + v["review_comments"].as_u64().unwrap_or(0),
        head_pipeline: None,
        // The branch can be deleted after a merge only when it is of this
        // repository, not of a fork.
        same_repository: v["head"]["repo"]["full_name"].is_string()
            && v["head"]["repo"]["full_name"] == v["base"]["repo"]["full_name"],
        node_id: text_of(v, "node_id"),
        // Said as null when it is not known yet; not said at all in a list.
        checking: state == "opened" && v.get("mergeable").is_some_and(Value::is_null),
        reviewers: v["requested_reviewers"]
            .as_array()
            .map(|all| all.iter().map(user_of).collect())
            .unwrap_or_default(),
        labels: v["labels"]
            .as_array()
            .map(|all| all.iter().map(|l| text_of(l, "name")).collect())
            .unwrap_or_default(),
    }
}

/// A run or a job, as the marks of the panel read it.
fn status_of(v: &Value) -> String {
    let status = text_of(v, "status");
    let said = if status == "completed" {
        text_of(v, "conclusion")
    } else {
        status
    };
    match said.as_str() {
        "failure" | "timed_out" | "startup_failure" | "error" => "failed".into(),
        "neutral" | "stale" => "skipped".into(),
        "cancelled" => "canceled".into(),
        "in_progress" => "running".into(),
        "queued" | "requested" | "waiting" => "pending".into(),
        "action_required" => "manual".into(),
        _ => said,
    }
}

fn run_of(v: &Value) -> Pipeline {
    let mut reference = text_of(v, "head_branch");
    let name = text_of(v, "name");
    if !name.is_empty() {
        reference = format!("{name} · {reference}");
    }
    Pipeline {
        id: v["id"].as_u64().unwrap_or(0),
        status: status_of(v),
        reference,
        sha: text_of(v, "head_sha"),
        web_url: text_of(v, "html_url"),
        created_at: text_of(v, "created_at"),
    }
}

fn job_of(v: &Value) -> Job {
    let seconds = |key: &str| {
        v[key]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
    };
    Job {
        id: v["id"].as_u64().unwrap_or(0),
        name: text_of(v, "name"),
        stage: text_of(v, "workflow_name"),
        status: status_of(v),
        duration: seconds("started_at")
            .zip(seconds("completed_at"))
            .map(|(from, to)| (to - from).num_seconds() as f64),
        allow_failure: false,
        web_url: text_of(v, "html_url"),
    }
}

fn release_of(v: &Value) -> Release {
    Release {
        id: v["id"].as_u64().unwrap_or(0),
        tag_name: text_of(v, "tag_name"),
        name: text_of(v, "name"),
        description: text_of(v, "body"),
        released_at: text_of(v, "published_at"),
        draft: v["draft"] == true,
        prerelease: v["prerelease"] == true,
        web_url: text_of(v, "html_url"),
        assets: v["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| (text_of(a, "name"), text_of(a, "browser_download_url")))
            .collect(),
    }
}

/// What each said last, in the order they spoke. A comment changes nothing;
/// a review dismissed is none.
pub fn verdicts(reviews: &[Value]) -> Vec<Verdict> {
    let mut found: Vec<Verdict> = Vec::new();
    for review in reviews {
        let state = text_of(review, "state");
        let user = user_of(&review["user"]).username;
        if matches!(
            state.as_str(),
            "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
        ) {
            found.retain(|v| v.user != user);
        }
        if matches!(state.as_str(), "APPROVED" | "CHANGES_REQUESTED") {
            found.push(Verdict {
                review: review["id"].as_u64().unwrap_or(0),
                user,
                approved: state == "APPROVED",
                sha: text_of(review, "commit_id"),
            });
        }
    }
    found
}

fn file_of(v: &Value) -> FileDiff {
    let status = text_of(v, "status");
    let new_path = text_of(v, "filename");
    let renamed = status == "renamed";
    let diff = text_of(v, "patch");
    FileDiff {
        old_path: if renamed {
            text_of(v, "previous_filename")
        } else {
            new_path.clone()
        },
        new_file: status == "added",
        renamed_file: renamed,
        deleted_file: status == "removed",
        // GitHub leaves the patch out of a big or binary file.
        too_large: diff.is_empty() && v["changes"].as_u64().unwrap_or(0) > 0,
        new_path,
        diff,
    }
}

fn note_of(v: &Value, position: Option<Position>) -> Note {
    Note {
        id: v["id"].as_u64().unwrap_or(0),
        body: text_of(v, "body"),
        author: user_of(&v["user"]),
        created_at: v["created_at"]
            .as_str()
            .or_else(|| v["submitted_at"].as_str())
            .unwrap_or_default()
            .to_string(),
        system: false,
        // Said by the other API: see `resolvable`.
        resolvable: false,
        resolved: false,
        position,
    }
}

/// The comments of a pull request as threads, in the order they began: those
/// of the conversation, what the reviews say, and those on lines (with their
/// answers). A thread on lines is named by its first comment.
pub fn threads(conversation: &[Value], reviews: &[Value], lines: &[Value]) -> Vec<Discussion> {
    let mut found: Vec<Discussion> = conversation
        .iter()
        .map(|c| Discussion {
            id: String::new(),
            node: String::new(),
            notes: vec![note_of(c, None)],
        })
        .collect();
    for review in reviews {
        let state = text_of(review, "state");
        let mut note = note_of(review, None);
        let verdict = match state.as_str() {
            "APPROVED" => Some(t!("gh.review_approved")),
            "CHANGES_REQUESTED" => Some(t!("gh.review_changes")),
            _ => None,
        };
        if let Some(verdict) = verdict {
            note.body = format!("{verdict}\n{}", note.body).trim().to_string();
        }
        if !note.body.is_empty() && state != "PENDING" {
            found.push(Discussion {
                id: String::new(),
                node: String::new(),
                notes: vec![note],
            });
        }
    }
    for comment in lines {
        let line = |key: &str| comment[key].as_u64();
        // The file is named as it is now, on both sides.
        let path = comment["path"].as_str().map(str::to_string);
        let at = line("line").or_else(|| line("original_line"));
        let left = comment["side"] == "LEFT";
        let position = Position {
            new_path: path.clone(),
            old_path: path,
            new_line: at.filter(|_| !left),
            old_line: at.filter(|_| left),
            // A comment on a whole file has no line and is not old.
            outdated: line("line").is_none() && comment["subject_type"] != "file",
        };
        let note = note_of(comment, Some(position));
        let root = comment["in_reply_to_id"]
            .as_u64()
            .unwrap_or(note.id)
            .to_string();
        match found.iter_mut().find(|d| d.id == root) {
            Some(thread) => thread.notes.push(note),
            None => found.push(Discussion {
                id: root,
                node: String::new(),
                notes: vec![note],
            }),
        }
    }
    found.sort_by(|a, b| {
        let at = |d: &Discussion| d.notes.first().map(|n| n.created_at.clone());
        at(a).cmp(&at(b))
    });
    found
}

/// Says of the threads on lines which are resolved, and how to change it.
/// `known`: as GraphQL gives them.
fn resolvable(threads: &mut [Discussion], known: &[Value]) {
    for k in known {
        let first = k["comments"]["nodes"][0]["databaseId"].as_u64();
        let root = first.map(|id| id.to_string()).unwrap_or_default();
        if root.is_empty() {
            continue;
        }
        if let Some(thread) = threads.iter_mut().find(|t| t.id == root) {
            thread.node = text_of(k, "id");
            if let Some(note) = thread.notes.first_mut() {
                note.resolvable = true;
                note.resolved = k["isResolved"] == true;
            }
        }
    }
}

/// What GitHub says went wrong.
fn message_of(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return body.chars().take(300).collect();
    };
    let mut said = text_of(&value, "message");
    if let Some(errors) = value["errors"].as_array() {
        for e in errors {
            let detail = e
                .as_str()
                .or_else(|| e["message"].as_str())
                .unwrap_or_default();
            if !detail.is_empty() {
                said.push_str(&format!(" — {detail}"));
            }
        }
    }
    said
}

/// `builder` with the certificate authority and the proxy given.
fn network(
    mut builder: reqwest::ClientBuilder,
    ca: &str,
    proxy: &str,
) -> Result<reqwest::Client, Error> {
    let fail = |e: String| Error::Network(e);
    if !ca.is_empty() {
        let pem = std::fs::read(ca).map_err(|e| fail(format!("{ca}: {e}")))?;
        if !String::from_utf8_lossy(&pem).contains("-----BEGIN CERTIFICATE-----") {
            return Err(fail(format!("{ca}: not a PEM certificate")));
        }
        let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| fail(format!("{ca}: {e}")))?;
        builder = builder.add_root_certificate(cert);
    }
    if !proxy.is_empty() {
        let proxy = reqwest::Proxy::all(proxy).map_err(|e| fail(format!("{proxy}: {e}")))?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|e| fail(e.to_string()))
}

/// The API of one repository, with the token of its server.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    /// `https://api.github.com`, or `https://host/api/v3` (Enterprise).
    base: String,
    token: String,
    /// `owner/name`.
    project: String,
    /// The address of the GraphQL API.
    graphql: String,
}

/// An answer: its text, whether more pages follow, and where it sends.
struct Answer {
    text: String,
    more: bool,
    location: Option<String>,
}

impl Client {
    /// `server`: the address of the web interface (`https://github.com`).
    /// Only `https` carries a token, but to this machine itself.
    pub fn new(server: &str, project: &str, token: &str) -> Result<Client, Error> {
        Client::with_network(server, project, token, "", "")
    }

    /// The same, with a certificate authority (the path of a PEM file) and a
    /// proxy for a server of a company (empty: none).
    pub fn with_network(
        server: &str,
        project: &str,
        token: &str,
        ca: &str,
        proxy: &str,
    ) -> Result<Client, Error> {
        let server = server.trim_end_matches('/');
        let local = ["http://localhost", "http://127.0.0.1"].iter().any(|l| {
            server
                .strip_prefix(l)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        });
        if !server.starts_with("https://") && !local {
            return Err(Error::Network(t!("gh.err_https").to_string()));
        }
        let (base, graphql) = if server == "https://github.com" {
            let base = "https://api.github.com";
            (base.to_string(), format!("{base}/graphql"))
        } else {
            (format!("{server}/api/v3"), format!("{server}/api/graphql"))
        };
        let builder = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent("ardoise-github")
            // An answer that sends elsewhere is not followed: the token
            // would go with it.
            .redirect(reqwest::redirect::Policy::none());
        let http = network(builder, ca, proxy)?;
        Ok(Client {
            http,
            base,
            token: token.trim().to_string(),
            project: encode(project),
            graphql,
        })
    }

    /// The same server, another of its repositories.
    pub fn of(&self, project: &str) -> Client {
        Client {
            project: encode(project),
            ..self.clone()
        }
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Result<Answer, Error> {
        let url = format!("{}{path}", self.base);
        self.send_as(method, url, body, "application/vnd.github+json")
            .await
    }

    /// The same, the answer in the form `accept` says.
    async fn send_as(
        &self,
        method: Method,
        url: String,
        body: Option<Value>,
        accept: &str,
    ) -> Result<Answer, Error> {
        let mut request = self
            .http
            .request(method, url)
            .header("accept", accept)
            .header("x-github-api-version", "2022-11-28")
            .bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| Error::Network(e.without_url().to_string()))?;
        let status = response.status();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let more = header("link").is_some_and(|l| l.contains("rel=\"next\""));
        let location = header("location");
        let text = response
            .text()
            .await
            .map_err(|e| Error::Network(e.without_url().to_string()))?;
        if status == StatusCode::UNAUTHORIZED {
            return Err(Error::Unauthorized);
        }
        if status.is_redirection() && location.is_some() {
            return Ok(Answer {
                text,
                more: false,
                location,
            });
        }
        if !status.is_success() {
            return Err(Error::Server(status.as_u16(), message_of(&text)));
        }
        Ok(Answer {
            text,
            more,
            location: None,
        })
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value, Error> {
        let answer = self.send(method, path, body).await?;
        // A renamed repository is answered by a redirect.
        if answer.location.is_some() {
            return Err(Error::Network(t!("gh.err_moved").to_string()));
        }
        serde_json::from_str(&answer.text).map_err(|e| Error::Network(e.to_string()))
    }

    async fn act(&self, method: Method, path: &str, body: Option<Value>) -> Result<(), Error> {
        self.send(method, path, body).await.map(|_| ())
    }

    /// Asks the other API: what only it does.
    async fn graph(&self, query: &str, variables: Value) -> Result<Value, Error> {
        let answer = self
            .send_as(
                Method::POST,
                self.graphql.clone(),
                Some(json!({"query": query, "variables": variables})),
                "application/json",
            )
            .await?;
        let mut value: Value =
            serde_json::from_str(&answer.text).map_err(|e| Error::Network(e.to_string()))?;
        // It refuses with a status that says all went well.
        match value["errors"].as_array().filter(|e| !e.is_empty()) {
            Some(errors) => {
                let said: Vec<String> = errors.iter().map(|e| text_of(e, "message")).collect();
                Err(Error::Server(422, said.join(" — ")))
            }
            None => Ok(value["data"].take()),
        }
    }

    /// Every page of a list, or of the list under `key`. `path` has a `?`.
    async fn list(&self, path: &str, key: Option<&str>, pages: u32) -> Result<Vec<Value>, Error> {
        self.list_more(path, key, pages).await.map(|(all, _)| all)
    }

    /// The same, and whether there are more after those pages.
    async fn list_more(
        &self,
        path: &str,
        key: Option<&str>,
        pages: u32,
    ) -> Result<(Vec<Value>, bool), Error> {
        let mut all = Vec::new();
        for page in 1..=pages {
            let answer = self
                .send(
                    Method::GET,
                    &format!("{path}&per_page=100&page={page}"),
                    None,
                )
                .await?;
            let value: Value =
                serde_json::from_str(&answer.text).map_err(|e| Error::Network(e.to_string()))?;
            let items = match key {
                Some(key) => value[key].as_array(),
                None => value.as_array(),
            };
            all.extend(items.cloned().unwrap_or_default());
            if !answer.more {
                return Ok((all, false));
            }
        }
        Ok((all, true))
    }

    fn at(&self, rest: &str) -> String {
        format!("/repos/{}{rest}", self.project)
    }

    fn pr(&self, number: u64) -> String {
        self.at(&format!("/pulls/{number}"))
    }

    pub async fn me(&self) -> Result<User, Error> {
        Ok(user_of(&self.call(Method::GET, "/user", None).await?))
    }

    pub async fn project(&self) -> Result<ProjectInfo, Error> {
        let v = self.call(Method::GET, &self.at(""), None).await?;
        // Not said to who can't change them: all may be allowed.
        let allowed = |key: &str| v[key].as_bool() != Some(false);
        let keys = [
            "allow_merge_commit",
            "allow_squash_merge",
            "allow_rebase_merge",
        ];
        Ok(ProjectInfo {
            default_branch: v["default_branch"].as_str().map(str::to_string),
            methods: METHODS
                .into_iter()
                .zip(keys)
                .filter(|(_, key)| allowed(key))
                .map(|(method, _)| method)
                .collect(),
            deletes_branches: v["delete_branch_on_merge"] == true,
            parent: v["parent"]["full_name"].as_str().map(str::to_string),
        })
    }

    pub async fn branches(&self) -> Result<Vec<Branch>, Error> {
        let found = self.list(&self.at("/branches?"), None, MAX_PAGES).await?;
        Ok(found
            .iter()
            .map(|b| Branch {
                name: text_of(b, "name"),
                default: false,
            })
            .collect())
    }

    // ─── Pull requests ──────────────────────────────────────────────────

    /// Those wanted, latest changed first, and whether there are more. Those
    /// a search finds come without their branches.
    pub async fn merge_requests(
        &self,
        wanted: &Wanted,
    ) -> Result<(Vec<MergeRequest>, bool), Error> {
        let search = wanted.search.trim();
        if let Ok(number) = search.trim_start_matches('#').parse::<u64>() {
            return match self.merge_request(number).await {
                Ok(found) => Ok((vec![found], false)),
                Err(Error::Server(404, _)) => Ok((Vec::new(), false)),
                Err(error) => Err(error),
            };
        }
        let state = wanted.state.as_str();
        let plain = search.is_empty() && !wanted.mine && !wanted.review;
        let (path, key) = if plain && matches!(state, "opened" | "all") {
            let state = if state == "all" { "all" } else { "open" };
            let path = format!("/pulls?state={state}&sort=updated&direction=desc");
            (self.at(&path), None)
        } else {
            let mut query = format!("repo:{} is:pr", self.project);
            query.push_str(match state {
                "opened" => " is:open",
                "merged" => " is:merged",
                "closed" => " is:closed is:unmerged",
                _ => "",
            });
            if wanted.mine {
                query.push_str(" author:@me");
            }
            if wanted.review {
                query.push_str(" review-requested:@me");
            }
            if !search.is_empty() {
                query.push_str(&format!(" {search}"));
            }
            let query = encode(&query);
            (
                format!("/search/issues?q={query}&sort=updated&order=desc"),
                Some("items"),
            )
        };
        let (found, more) = self.list_more(&path, key, wanted.pages.max(1)).await?;
        Ok((found.iter().map(request_of).collect(), more))
    }

    pub async fn merge_request(&self, number: u64) -> Result<MergeRequest, Error> {
        Ok(request_of(
            &self.call(Method::GET, &self.pr(number), None).await?,
        ))
    }

    /// Makes it; who reads it and its labels are given after (`around`).
    pub async fn create(&self, new: &NewMergeRequest) -> Result<MergeRequest, Error> {
        // The branch of a fork is named with its owner.
        let head = match new.from.split_once('/') {
            Some((owner, _)) => format!("{owner}:{}", new.source.trim()),
            None => new.source.trim().to_string(),
        };
        let mut body = json!({
            "head": head,
            "base": new.target.trim(),
            "title": new.title.trim(),
            "body": new.description,
            "draft": new.draft,
        });
        if !new.from.is_empty() {
            // Two forks of one owner have the same name of branch.
            let name = new.from.split_once('/').map_or("", |(_, name)| name);
            body["head_repo"] = json!(name);
        }
        Ok(request_of(
            &self
                .call(Method::POST, &self.at("/pulls"), Some(body))
                .await?,
        ))
    }

    /// Makes who reads it and its labels those given.
    pub async fn around(
        &self,
        before: &MergeRequest,
        reviewers: &[User],
        labels: &[String],
    ) -> Result<(), Error> {
        let names = |of: &[User], but: &[User]| -> Vec<String> {
            of.iter()
                .filter(|u| !but.iter().any(|b| b.username == u.username))
                .map(|u| u.username.clone())
                .collect()
        };
        let path = format!("{}/requested_reviewers", self.pr(before.iid));
        for (method, who) in [
            (Method::POST, names(reviewers, &before.reviewers)),
            (Method::DELETE, names(&before.reviewers, reviewers)),
        ] {
            if !who.is_empty() {
                self.act(method, &path, Some(json!({ "reviewers": who })))
                    .await?;
            }
        }
        if labels != before.labels {
            let path = self.at(&format!("/issues/{}/labels", before.iid));
            self.act(Method::PUT, &path, Some(json!({ "labels": labels })))
                .await?;
        }
        Ok(())
    }

    pub async fn edit(&self, before: &MergeRequest, to: &Edited) -> Result<(), Error> {
        let mut body = json!({"title": to.title.trim(), "body": to.description});
        if to.target != before.target_branch {
            body["base"] = json!(to.target);
        }
        self.act(Method::PATCH, &self.pr(before.iid), Some(body))
            .await?;
        self.around(before, &to.reviewers, &to.labels).await
    }

    pub async fn set_draft(&self, node: &str, draft: bool) -> Result<(), Error> {
        let verb = if draft {
            "convertPullRequestToDraft"
        } else {
            "markPullRequestReadyForReview"
        };
        let query = format!(
            "mutation($id: ID!) {{ {verb}(input: {{pullRequestId: $id}}) {{ clientMutationId }} }}"
        );
        self.graph(&query, json!({ "id": node })).await.map(|_| ())
    }

    /// Merges the target into its branch, in the background. `sha`: the head
    /// that was looked at.
    pub async fn update_branch(&self, number: u64, sha: &str) -> Result<(), Error> {
        self.act(
            Method::PUT,
            &format!("{}/update-branch", self.pr(number)),
            Some(json!({ "expected_head_sha": sha })),
        )
        .await
    }

    /// How many commits of the target it does not have.
    pub async fn behind(&self, target: &str, sha: &str) -> Result<u64, Error> {
        let found = self.compare(target, sha).await?;
        Ok(found["behind_by"].as_u64().unwrap_or(0))
    }

    /// Who can be asked to read a pull request.
    pub async fn people(&self) -> Result<Vec<User>, Error> {
        // The first is only for who can push.
        let found = match self.list(&self.at("/collaborators?"), None, 3).await {
            Ok(found) => found,
            Err(_) => self.list(&self.at("/assignees?"), None, 3).await?,
        };
        Ok(found.iter().map(user_of).collect())
    }

    pub async fn labels(&self) -> Result<Vec<String>, Error> {
        let found = self.list(&self.at("/labels?"), None, 3).await?;
        Ok(found.iter().map(|l| text_of(l, "name")).collect())
    }

    pub async fn set_open(&self, number: u64, open: bool) -> Result<(), Error> {
        let state = if open { "open" } else { "closed" };
        self.act(
            Method::PATCH,
            &self.pr(number),
            Some(json!({ "state": state })),
        )
        .await
    }

    /// Merges. `sha`: the head that was looked at; GitHub refuses if the
    /// branch moved since. `branch`: the one to delete once merged.
    pub async fn merge(
        &self,
        number: u64,
        sha: &str,
        how: &MergeOptions,
        branch: Option<&str>,
    ) -> Result<(), Error> {
        self.act(
            Method::PUT,
            &format!("{}/merge", self.pr(number)),
            Some(json!({ "sha": sha, "merge_method": how.method })),
        )
        .await?;
        match branch.filter(|_| how.remove_source) {
            Some(branch) => {
                let path = self.at(&format!("/git/refs/heads/{}", encode(branch)));
                match self.act(Method::DELETE, &path, None).await {
                    // Already deleted by the repository's own setting. Another
                    // refusal (a protected branch) is said.
                    Err(Error::Server(404, _)) => Ok(()),
                    Err(Error::Server(422, said)) if said.contains("does not exist") => Ok(()),
                    other => other.map_err(|e| {
                        Error::Network(
                            t!("gh.err_branch_kept", why = e.to_string().as_str()).to_string(),
                        )
                    }),
                }
            }
            None => Ok(()),
        }
    }

    /// A review of the commit seen: `APPROVE` or `REQUEST_CHANGES` (which
    /// needs words).
    pub async fn review(
        &self,
        number: u64,
        sha: &str,
        event: &str,
        body: &str,
    ) -> Result<(), Error> {
        self.act(
            Method::POST,
            &format!("{}/reviews", self.pr(number)),
            Some(json!({"commit_id": sha, "event": event, "body": body})),
        )
        .await
    }

    /// Takes back a review: GitHub wants to know why.
    pub async fn dismiss(&self, number: u64, review: u64, why: &str) -> Result<(), Error> {
        self.act(
            Method::PUT,
            &format!("{}/reviews/{review}/dismissals", self.pr(number)),
            Some(json!({ "message": why })),
        )
        .await
    }

    pub async fn diffs(&self, number: u64) -> Result<Vec<FileDiff>, Error> {
        let path = format!("{}/files?", self.pr(number));
        Ok(self
            .list(&path, None, MAX_PAGES)
            .await?
            .iter()
            .map(file_of)
            .collect())
    }

    async fn compare(&self, base: &str, head: &str) -> Result<Value, Error> {
        let path = self.at(&format!(
            "/compare/{}...{}?per_page=1",
            encode(base),
            encode(head)
        ));
        self.call(Method::GET, &path, None).await
    }

    /// The commit two others have in common: what the diff of a pull request
    /// is from.
    pub async fn merge_base(&self, base: &str, head: &str) -> Result<String, Error> {
        let found = self.compare(base, head).await?;
        Ok(text_of(&found["merge_base_commit"], "sha"))
    }

    /// The text of a file at a commit.
    pub async fn file(&self, path: &str, sha: &str) -> Result<String, Error> {
        let path = self.at(&format!("/contents/{}?ref={}", encode(path), encode(sha)));
        let url = format!("{}{path}", self.base);
        let answer = self
            .send_as(Method::GET, url, None, "application/vnd.github.raw+json")
            .await?;
        Ok(answer.text)
    }

    /// The comments, and what each reviewer said last.
    pub async fn discussions(&self, number: u64) -> Result<(Vec<Discussion>, Vec<Verdict>), Error> {
        let conversation = self.at(&format!("/issues/{number}/comments?"));
        let (reviews, lines) = (self.pr(number), self.pr(number));
        let (reviews, lines) = (format!("{reviews}/reviews?"), format!("{lines}/comments?"));
        let (conversation, reviews, lines, known) = tokio::join!(
            self.list(&conversation, None, MAX_PAGES),
            self.list(&reviews, None, MAX_PAGES),
            self.list(&lines, None, MAX_PAGES),
            self.line_threads(number),
        );
        let (reviews, lines) = (reviews?, lines?);
        let mut found = threads(&conversation?, &reviews, &lines);
        // A token that can't ask: the threads are read, not resolved.
        resolvable(&mut found, &known.unwrap_or_default());
        Ok((found, verdicts(&reviews)))
    }

    /// The threads on lines, as GraphQL has them.
    async fn line_threads(&self, number: u64) -> Result<Vec<Value>, Error> {
        let (owner, name) = self.project.split_once('/').unwrap_or_default();
        let query = "query($owner: String!, $name: String!, $number: Int!, $after: String) {
            repository(owner: $owner, name: $name) { pullRequest(number: $number) {
                reviewThreads(first: 100, after: $after) {
                    pageInfo { hasNextPage endCursor }
                    nodes { id isResolved comments(first: 1) { nodes { databaseId } } }
                } } } }";
        let mut all = Vec::new();
        let mut after = Value::Null;
        for _ in 0..MAX_PAGES {
            let variables = json!({"owner": owner, "name": name, "number": number, "after": after});
            let found = self.graph(query, variables).await?;
            let found = &found["repository"]["pullRequest"]["reviewThreads"];
            all.extend(found["nodes"].as_array().cloned().unwrap_or_default());
            if found["pageInfo"]["hasNextPage"] != true {
                break;
            }
            after = found["pageInfo"]["endCursor"].clone();
        }
        Ok(all)
    }

    /// `node`: the name of the thread in GraphQL.
    pub async fn resolve(&self, node: &str, resolved: bool) -> Result<(), Error> {
        let verb = if resolved {
            "resolveReviewThread"
        } else {
            "unresolveReviewThread"
        };
        let query = format!(
            "mutation($id: ID!) {{ {verb}(input: {{threadId: $id}}) {{ clientMutationId }} }}"
        );
        self.graph(&query, json!({ "id": node })).await.map(|_| ())
    }

    /// A new thread on a line of the diff, as it is at the commit `sha`.
    pub async fn comment_line(
        &self,
        number: u64,
        sha: &str,
        line: &Line,
        body: &str,
    ) -> Result<(), Error> {
        let (at, side) = match line.new {
            Some(new) => (Some(new), "RIGHT"),
            None => (line.old, "LEFT"),
        };
        self.act(
            Method::POST,
            &format!("{}/comments", self.pr(number)),
            Some(
                json!({"body": body, "commit_id": sha, "path": line.new_path,
                        "line": at, "side": side}),
            ),
        )
        .await
    }

    pub async fn comment(&self, number: u64, body: &str) -> Result<(), Error> {
        self.act(
            Method::POST,
            &self.at(&format!("/issues/{number}/comments")),
            Some(json!({ "body": body })),
        )
        .await
    }

    /// An answer in a thread on lines.
    pub async fn reply(&self, number: u64, thread: &str, body: &str) -> Result<(), Error> {
        let path = format!("{}/comments/{}/replies", self.pr(number), encode(thread));
        self.act(Method::POST, &path, Some(json!({ "body": body })))
            .await
    }

    // ─── GitHub Actions ─────────────────────────────────────────────────

    async fn runs(&self, query: &str, pages: u32) -> Result<(Vec<Pipeline>, bool), Error> {
        let path = self.at(&format!("/actions/runs?{query}"));
        let (found, more) = self.list_more(&path, Some("workflow_runs"), pages).await?;
        Ok((found.iter().map(run_of).collect(), more))
    }

    /// The runs for the commit at the head of a pull request.
    pub async fn commit_pipelines(&self, sha: &str) -> Result<Vec<Pipeline>, Error> {
        let query = format!("head_sha={}", encode(sha));
        self.runs(&query, 1).await.map(|(found, _)| found)
    }

    /// The latest runs, and whether there are more.
    pub async fn pipelines(&self, pages: u32) -> Result<(Vec<Pipeline>, bool), Error> {
        self.runs("exclude_pull_requests=false", pages.max(1)).await
    }

    pub async fn pipeline(&self, run: u64) -> Result<Pipeline, Error> {
        let path = self.at(&format!("/actions/runs/{run}"));
        Ok(run_of(&self.call(Method::GET, &path, None).await?))
    }

    /// What others than GitHub Actions say of a commit: the checks of apps,
    /// and the statuses given the old way.
    pub async fn checks(&self, sha: &str) -> Vec<Check> {
        let at = self.at(&format!("/commits/{}", encode(sha)));
        let (runs, statuses) = (format!("{at}/check-runs?"), format!("{at}/status?"));
        let (runs, statuses) = tokio::join!(
            self.list(&runs, Some("check_runs"), MAX_PAGES),
            self.list(&statuses, Some("statuses"), MAX_PAGES),
        );
        let runs = runs.unwrap_or_default();
        let apps = runs
            .iter()
            .filter(|c| c["app"]["slug"] != "github-actions")
            .map(|c| Check {
                name: text_of(c, "name"),
                status: status_of(c),
                web_url: c["details_url"]
                    .as_str()
                    .or_else(|| c["html_url"].as_str())
                    .unwrap_or_default()
                    .to_string(),
            });
        let statuses = statuses.unwrap_or_default();
        let old = statuses.iter().map(|c| Check {
            name: text_of(c, "context"),
            status: status_of(&json!({ "status": c["state"] })),
            web_url: text_of(c, "target_url"),
        });
        apps.chain(old).collect()
    }

    pub async fn jobs(&self, run: u64) -> Result<Vec<Job>, Error> {
        let path = self.at(&format!("/actions/runs/{run}/jobs?filter=latest"));
        Ok(self
            .list(&path, Some("jobs"), MAX_PAGES)
            .await?
            .iter()
            .map(job_of)
            .collect())
    }

    /// The workflows that can be started by hand, with what they ask for, as
    /// their files on the branch `reference` say.
    pub async fn workflows(&self, reference: &str) -> Result<Vec<Workflow>, Error> {
        let found = self
            .list(&self.at("/actions/workflows?"), Some("workflows"), 1)
            .await?;
        let mut reading = tokio::task::JoinSet::new();
        for (at, w) in found.iter().enumerate() {
            let Ok(mut workflow) = serde_json::from_value::<Workflow>(w.clone()) else {
                continue;
            };
            // Those of GitHub itself have no file.
            if workflow.state != "active" || !workflow.path.starts_with(".github/") {
                continue;
            }
            let (client, reference) = (self.clone(), reference.to_string());
            reading.spawn(async move {
                let file = client.file(&workflow.path, &reference).await.ok()?;
                workflow.inputs = inputs_of(&file)?;
                Some((at, workflow))
            });
        }
        let mut all: Vec<(usize, Workflow)> =
            reading.join_all().await.into_iter().flatten().collect();
        all.sort_by_key(|(at, _)| *at);
        Ok(all.into_iter().map(|(_, w)| w).collect())
    }

    pub async fn run_workflow(
        &self,
        workflow: u64,
        reference: &str,
        inputs: &[(String, String)],
    ) -> Result<(), Error> {
        let inputs: serde_json::Map<String, Value> = inputs
            .iter()
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect();
        self.act(
            Method::POST,
            &self.at(&format!("/actions/workflows/{workflow}/dispatches")),
            Some(json!({ "ref": reference.trim(), "inputs": inputs })),
        )
        .await
    }

    /// `retry` (the jobs that failed), `rerun` (all) or `cancel`.
    pub async fn pipeline_action(&self, run: u64, action: &str) -> Result<(), Error> {
        let verb = if action == "retry" {
            "rerun-failed-jobs"
        } else {
            action
        };
        let path = self.at(&format!("/actions/runs/{run}/{verb}"));
        self.act(Method::POST, &path, None).await
    }

    pub async fn delete_pipeline(&self, run: u64) -> Result<(), Error> {
        self.act(
            Method::DELETE,
            &self.at(&format!("/actions/runs/{run}")),
            None,
        )
        .await
    }

    pub async fn rerun_job(&self, job: u64) -> Result<(), Error> {
        let path = self.at(&format!("/actions/jobs/{job}/rerun"));
        self.act(Method::POST, &path, None).await
    }

    /// What a job wrote. GitHub sends to where the file is, which is read
    /// without the token: the address carries its own right.
    pub async fn job_log(&self, job: u64) -> Result<String, Error> {
        let path = self.at(&format!("/actions/jobs/{job}/logs"));
        let answer = self.send(Method::GET, &path, None).await?;
        let Some(location) = answer.location else {
            return Ok(answer.text);
        };
        let failed = |e: reqwest::Error| Error::Network(e.without_url().to_string());
        let response = self.http.get(location).send().await.map_err(failed)?;
        if !response.status().is_success() {
            return Err(Error::Server(response.status().as_u16(), String::new()));
        }
        response.text().await.map_err(failed)
    }

    // ─── Tags ───────────────────────────────────────────────────────────

    /// The tags, and whether there are more.
    pub async fn tags(&self, pages: u32) -> Result<(Vec<Tag>, bool), Error> {
        let (found, more) = self
            .list_more(&self.at("/tags?"), None, pages.max(1))
            .await?;
        let tags = found
            .iter()
            .map(|t| Tag {
                name: text_of(t, "name"),
                message: None,
                protected: false,
                commit: Commit {
                    short_id: text_of(&t["commit"], "sha").chars().take(8).collect(),
                    title: String::new(),
                },
            })
            .collect();
        Ok((tags, more))
    }

    pub async fn releases(&self) -> Result<Vec<Release>, Error> {
        let found = self.list(&self.at("/releases?"), None, MAX_PAGES).await?;
        Ok(found.iter().map(release_of).collect())
    }

    /// Publishes a tag, or changes what it was published with.
    pub async fn release(&self, new: &NewRelease) -> Result<(), Error> {
        let mut body = json!({"tag_name": new.tag, "name": new.name.trim(),
                              "body": new.notes, "prerelease": new.prerelease});
        match new.known {
            Some(id) => {
                let path = self.at(&format!("/releases/{id}"));
                self.act(Method::PATCH, &path, Some(body)).await
            }
            None => {
                body["draft"] = json!(false);
                self.act(Method::POST, &self.at("/releases"), Some(body))
                    .await
            }
        }
    }

    /// The notes GitHub writes by itself: the pull requests since the last
    /// release.
    pub async fn release_notes(&self, tag: &str) -> Result<String, Error> {
        let path = self.at("/releases/generate-notes");
        let body = json!({ "tag_name": tag });
        let found = self.call(Method::POST, &path, Some(body)).await?;
        Ok(text_of(&found, "body"))
    }

    /// The tag stays.
    pub async fn delete_release(&self, id: u64) -> Result<(), Error> {
        self.act(Method::DELETE, &self.at(&format!("/releases/{id}")), None)
            .await
    }

    /// A tag at `reference`; with a message it is annotated.
    pub async fn create_tag(
        &self,
        name: &str,
        reference: &str,
        message: &str,
    ) -> Result<(), Error> {
        let commit = self
            .call(
                Method::GET,
                &self.at(&format!("/commits/{}", encode(reference.trim()))),
                None,
            )
            .await?;
        let mut sha = text_of(&commit, "sha");
        if !message.trim().is_empty() {
            let tag = self
                .call(
                    Method::POST,
                    &self.at("/git/tags"),
                    Some(json!({"tag": name.trim(), "message": message.trim(),
                                "object": sha, "type": "commit"})),
                )
                .await?;
            sha = text_of(&tag, "sha");
        }
        self.act(
            Method::POST,
            &self.at("/git/refs"),
            Some(json!({"ref": format!("refs/tags/{}", name.trim()), "sha": sha})),
        )
        .await
    }

    pub async fn delete_tag(&self, name: &str) -> Result<(), Error> {
        let path = self.at(&format!("/git/refs/tags/{}", encode(name)));
        self.act(Method::DELETE, &path, None).await
    }
}

#[cfg(test)]
pub mod mock {
    //! A server of a few lines that answers what a test tells it to, and
    //! keeps what it was asked.

    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    pub struct Asked {
        /// `GET /api/v4/user`
        pub line: String,
        pub authorization: String,
        pub body: String,
    }

    pub struct Server {
        pub address: String,
        pub asked: Arc<Mutex<Vec<Asked>>>,
    }

    /// `answers`: for each request in turn, the status, more headers and the
    /// body.
    pub fn serve(answers: Vec<(u16, &'static str, &'static str)>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for (status, headers, body) in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let (mut authorization, mut length) = (String::new(), 0);
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap();
                    match name.to_lowercase().as_str() {
                        "authorization" => authorization = value.trim().to_string(),
                        "content-length" => length = value.trim().parse().unwrap(),
                        _ => {}
                    }
                }
                let mut sent = vec![0; length];
                reader.read_exact(&mut sent).unwrap();
                seen.lock().unwrap().push(Asked {
                    line: line.trim_end().trim_end_matches(" HTTP/1.1").to_string(),
                    authorization,
                    body: String::from_utf8(sent).unwrap(),
                });
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                    body.len()
                );
            }
        });
        Server { address, asked }
    }

    impl Server {
        pub fn lines(&self) -> Vec<String> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .map(|a| a.line.clone())
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn client(server: &mock::Server) -> Client {
        Client::new(&server.address, "me/app", "tok").unwrap()
    }

    #[test]
    fn github_has_its_api_apart_and_enterprise_beside_the_site() {
        let at = |server: &str| Client::new(server, "a/b", "t").unwrap().base;
        assert_eq!(at("https://github.com"), "https://api.github.com");
        assert_eq!(at("https://git.corp.com/"), "https://git.corp.com/api/v3");
        assert!(Client::new("http://github.com", "a/b", "t").is_err());
    }

    #[test]
    fn the_open_ones_are_listed_with_their_branches() {
        let body = r#"[{"number": 1, "state": "open",
              "head": {"ref": "a", "sha": "s", "repo": {"full_name": "me/app"}},
              "base": {"ref": "main", "repo": {"full_name": "me/app"}},
              "requested_reviewers": [{"login": "bob"}], "labels": [{"name": "bug"}]},
             {"number": 2, "state": "open",
              "head": {"ref": "b", "repo": {"full_name": "other/app"}},
              "base": {"ref": "main", "repo": {"full_name": "me/app"}}}]"#;
        let server = mock::serve(vec![(200, "Link: <x>; rel=\"next\"\r\n", body)]);
        let wanted = Wanted {
            state: "opened".into(),
            ..Wanted::default()
        };
        let (found, more) = block(client(&server).merge_requests(&wanted)).unwrap();
        assert!(more && found[0].same_repository);
        assert_eq!(found[0].reviewers[0].username, "bob");
        assert_eq!(found[0].labels, ["bug"]);
        assert!(!found[1].same_repository, "a fork's branch is not ours");
        assert!(!found[0].checking, "a list does not say");
        assert!(server.lines()[0].starts_with("GET /api/v3/repos/me/app/pulls?state=open"));
    }

    #[test]
    fn those_merged_mine_or_with_words_are_searched_for() {
        let merged = r#"{"items": [{"number": 1, "state": "closed",
            "pull_request": {"merged_at": "2026-01-01T00:00:00Z"}}]}"#;
        let server = mock::serve(vec![
            (200, "", merged),
            (200, "", r#"{"items": []}"#),
            (200, "", r#"{"number": 12, "mergeable": null}"#),
            (404, "", r#"{"message": "Not Found"}"#),
        ]);
        let api = client(&server);
        let mut wanted = Wanted {
            state: "merged".into(),
            ..Wanted::default()
        };
        let (found, _) = block(api.merge_requests(&wanted)).unwrap();
        assert_eq!(found[0].state, "merged");
        wanted = Wanted {
            state: "opened".into(),
            review: true,
            search: "two words".into(),
            ..Wanted::default()
        };
        block(api.merge_requests(&wanted)).unwrap();
        wanted.search = "#12".into();
        let (found, _) = block(api.merge_requests(&wanted)).unwrap();
        assert!(found[0].iid == 12 && found[0].checking);
        assert_eq!(block(api.merge_requests(&wanted)), Ok((Vec::new(), false)));
        let lines = server.lines();
        assert!(lines[0].starts_with(
            "GET /api/v3/search/issues?q=repo%3Ame/app%20is%3Apr%20is%3Amerged&sort=updated"
        ));
        assert!(lines[1].contains("is%3Aopen%20review-requested%3A%40me%20two%20words&"));
        assert_eq!(lines[2], "GET /api/v3/repos/me/app/pulls/12");
    }

    #[test]
    fn the_ways_to_merge_are_those_allowed() {
        let server = mock::serve(vec![
            (
                200,
                "",
                r#"{"default_branch": "main", "allow_merge_commit": false,
                    "allow_squash_merge": true, "allow_rebase_merge": true,
                    "delete_branch_on_merge": true, "parent": {"full_name": "team/app"}}"#,
            ),
            (200, "", r#"{"default_branch": "main"}"#),
        ]);
        let api = client(&server);
        let info = block(api.project()).unwrap();
        assert_eq!(info.methods, ["squash", "rebase"]);
        assert!(info.deletes_branches);
        assert_eq!(info.parent.as_deref(), Some("team/app"));
        // Not said without the rights: all may be.
        assert_eq!(block(api.project()).unwrap().methods, METHODS);
    }

    #[test]
    fn from_a_fork_the_branch_is_named_with_its_owner() {
        let server = mock::serve(vec![(201, "", r#"{"number": 4}"#), (200, "", "{}")]);
        let api = client(&server);
        let new = NewMergeRequest {
            from: "ada/app".into(),
            source: "topic".into(),
            labels: vec!["bug".into()],
            ..NewMergeRequest::default()
        };
        let made = block(api.create(&new)).unwrap();
        block(api.around(&made, &new.reviewers, &new.labels)).unwrap();
        let asked = server.asked.lock().unwrap().clone();
        let sent: Value = serde_json::from_str(&asked[0].body).unwrap();
        assert_eq!(sent["head"], "ada:topic");
        assert_eq!(asked[1].line, "PUT /api/v3/repos/me/app/issues/4/labels");
        assert_eq!(asked.len(), 2, "nobody to ask");
    }

    #[test]
    fn an_edit_asks_the_new_reviewers_and_frees_the_others() {
        let server = mock::serve(vec![(200, "", "{}"); 3]);
        let user = |name: &str| User {
            username: name.into(),
            ..User::default()
        };
        let before = MergeRequest {
            iid: 4,
            target_branch: "main".into(),
            reviewers: vec![user("ada"), user("bob")],
            ..MergeRequest::default()
        };
        let to = Edited {
            title: " t ".into(),
            target: "main".into(),
            reviewers: vec![user("bob"), user("eve")],
            ..Edited::default()
        };
        block(client(&server).edit(&before, &to)).unwrap();
        let asked = server.asked.lock().unwrap().clone();
        assert_eq!(asked[0].body, r#"{"body":"","title":"t"}"#);
        assert!(asked[1].line.starts_with("POST ") && asked[1].body.contains("eve"));
        assert!(asked[2].line.starts_with("DELETE ") && asked[2].body.contains("ada"));
        assert!(!asked[2].body.contains("bob"));
    }

    #[test]
    fn the_other_api_says_no_with_a_status_that_says_yes() {
        let server = mock::serve(vec![
            (200, "", r#"{"data": {}}"#),
            (200, "", r#"{"data": null, "errors": [{"message": "no"}]}"#),
        ]);
        let api = client(&server);
        block(api.set_draft("PR_1", false)).unwrap();
        assert_eq!(
            block(api.resolve("T1", true)),
            Err(Error::Server(422, "no".into()))
        );
        let asked = server.asked.lock().unwrap().clone();
        assert_eq!(asked[0].line, "POST /api/graphql");
        assert!(asked[0].body.contains("markPullRequestReadyForReview"));
        assert!(asked[1].body.contains("resolveReviewThread") && asked[1].body.contains("T1"));
    }

    #[test]
    fn a_line_is_commented_on_its_side() {
        let server = mock::serve(vec![(201, "", "{}"); 2]);
        let api = client(&server);
        let mut line = Line {
            old_path: "old".into(),
            new_path: "new".into(),
            old: Some(3),
            new: Some(4),
        };
        block(api.comment_line(1, "abc", &line, "why?")).unwrap();
        line.new = None;
        block(api.comment_line(1, "abc", &line, "why?")).unwrap();
        let asked = server.asked.lock().unwrap().clone();
        let sent: Vec<Value> = asked
            .iter()
            .map(|a| serde_json::from_str(&a.body).unwrap())
            .collect();
        assert_eq!(
            sent[0],
            json!({"body": "why?", "commit_id": "abc", "path": "new", "line": 4, "side": "RIGHT"})
        );
        assert_eq!(
            (&sent[1]["line"], &sent[1]["side"]),
            (&json!(3), &json!("LEFT"))
        );
    }

    #[test]
    fn only_the_lines_of_the_diff_take_a_comment() {
        let file = FileDiff {
            diff: "@@ -10,3 +10,3 @@ fn x\n a\n-b\n+c\n d\n@@ -30 +30,2 @@\n e\n+f".into(),
            ..FileDiff::default()
        };
        let has = |old, new| file.has_line(old, new);
        assert!(has(Some(10), Some(10)) && has(None, Some(11)) && has(Some(11), None));
        assert!(has(Some(12), Some(12)) && has(None, Some(31)));
        assert!(!has(Some(9), Some(9)) && !has(None, Some(13)) && !has(Some(31), None));
        assert!(FileDiff::default().has_line(None, Some(1)), "not known");
    }

    #[test]
    fn what_each_said_last_counts() {
        let review = |user: &str, state: &str| json!({"id": 1, "user": {"login": user}, "state": state, "commit_id": "c"});
        let found = verdicts(&[
            review("ada", "CHANGES_REQUESTED"),
            review("bob", "APPROVED"),
            review("ada", "APPROVED"),
            review("ada", "COMMENTED"),
            review("eve", "APPROVED"),
            review("eve", "DISMISSED"),
        ]);
        let said: Vec<_> = found
            .iter()
            .map(|v| (v.user.as_str(), v.approved))
            .collect();
        assert_eq!(said, [("bob", true), ("ada", true)]);
    }

    #[test]
    fn the_checks_are_those_of_others_than_actions() {
        let server = mock::serve(vec![
            (
                200,
                "",
                r#"{"check_runs": [
                    {"name": "build", "status": "completed", "conclusion": "success", "app": {"slug": "github-actions"}},
                    {"name": "codecov", "status": "in_progress", "app": {"slug": "codecov"}, "details_url": "https://x/c"}],
                    "statuses": [{"context": "ci/jenkins", "state": "error", "target_url": "https://x/j"}]}"#
            );
            2
        ]);
        let found = block(client(&server).checks("abc"));
        let said: Vec<_> = found
            .iter()
            .map(|c| (c.name.as_str(), c.status.as_str(), c.web_url.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                ("codecov", "running", "https://x/c"),
                ("ci/jenkins", "failed", "https://x/j")
            ]
        );
    }

    #[test]
    fn a_workflow_says_whether_it_starts_by_hand_and_with_what() {
        assert_eq!(inputs_of("on: push"), None);
        assert_eq!(inputs_of("on: [push, workflow_dispatch]"), Some(Vec::new()));
        assert_eq!(
            inputs_of("on:\n  push:\n  workflow_dispatch:\n"),
            Some(Vec::new())
        );
        assert_eq!(inputs_of("not: {a workflow"), None);
        let found = inputs_of(
            "on:
  workflow_dispatch:
    inputs:
      version: {description: What to publish, required: true}
      channel:
        type: choice
        options: [stable, beta]
      sign: {type: boolean, default: true}
      dry: {type: boolean}
      count: {type: number, default: 3}
",
        )
        .unwrap();
        let said: Vec<_> = found
            .iter()
            .map(|i| (i.name.as_str(), i.value.as_str(), i.required))
            .collect();
        assert_eq!(
            said,
            [
                ("version", "", true),
                ("channel", "stable", false),
                ("sign", "true", false),
                ("dry", "false", false),
                ("count", "3", false)
            ]
        );
        assert_eq!(found[0].about, "What to publish");
        assert_eq!(
            found[1].kind,
            InputKind::Choice(vec!["stable".into(), "beta".into()])
        );
        assert_eq!(found[2].kind, InputKind::Yes);
    }

    #[test]
    fn a_release_is_made_changed_and_deleted() {
        let server = mock::serve(vec![(200, "", "{}"); 3]);
        let api = client(&server);
        let mut new = NewRelease {
            tag: "v1".into(),
            prerelease: true,
            ..NewRelease::default()
        };
        block(api.release(&new)).unwrap();
        new.known = Some(7);
        block(api.release(&new)).unwrap();
        block(api.delete_release(7)).unwrap();
        let p = "/api/v3/repos/me/app/releases";
        assert_eq!(
            server.lines(),
            [
                format!("POST {p}"),
                format!("PATCH {p}/7"),
                format!("DELETE {p}/7")
            ]
        );
        assert!(server.asked.lock().unwrap()[0]
            .body
            .contains("\"prerelease\":true"));
    }

    #[test]
    fn a_server_asked_too_much_is_not_a_wrong_token() {
        let limit = Error::Server(403, "API rate limit exceeded".into());
        assert!(limit.passes() && Error::Server(502, String::new()).passes());
        assert!(!Error::Server(403, "Resource protected by SSO".into()).passes());
    }

    #[test]
    fn a_merge_asks_for_the_commit_seen_then_deletes_the_branch() {
        let server = mock::serve(vec![(200, "", "{}"), (204, "", "")]);
        let how = MergeOptions {
            method: "squash".into(),
            remove_source: true,
        };
        block(client(&server).merge(3, "abc", &how, Some("feat/x"))).unwrap();
        let asked = server.asked.lock().unwrap().clone();
        let sent: Value = serde_json::from_str(&asked[0].body).unwrap();
        assert_eq!(
            (sent["sha"].as_str(), sent["merge_method"].as_str()),
            (Some("abc"), Some("squash"))
        );
        assert_eq!(
            asked[1].line,
            "DELETE /api/v3/repos/me/app/git/refs/heads/feat/x"
        );
        assert_eq!(asked[0].authorization, "Bearer tok");
    }

    #[test]
    fn a_refused_merge_deletes_nothing() {
        let server = mock::serve(vec![
            (409, "", r#"{"message": "Head branch was modified"}"#),
            (204, "", ""),
        ]);
        let how = MergeOptions {
            remove_source: true,
            ..Default::default()
        };
        assert_eq!(
            block(client(&server).merge(3, "old", &how, Some("x"))),
            Err(Error::Server(409, "Head branch was modified".into()))
        );
        assert_eq!(server.lines().len(), 1);
    }

    #[test]
    fn a_branch_github_will_not_delete_is_said() {
        let server = mock::serve(vec![
            (200, "", "{}"),
            (
                422,
                "",
                r#"{"message": "Cannot delete a protected branch"}"#,
            ),
            (200, "", "{}"),
            (422, "", r#"{"message": "Reference does not exist"}"#),
        ]);
        let api = client(&server);
        let how = MergeOptions {
            remove_source: true,
            ..Default::default()
        };
        assert!(block(api.merge(1, "a", &how, Some("develop"))).is_err());
        assert!(block(api.merge(2, "b", &how, Some("gone"))).is_ok());
    }

    #[test]
    fn the_log_of_a_job_is_read_where_it_is_without_the_token() {
        let store = mock::serve(vec![(200, "", "line one")]);
        let location: &'static str =
            Box::leak(format!("Location: {}/blob?sig=1\r\n", store.address).into_boxed_str());
        let server = mock::serve(vec![(302, location, "")]);
        assert_eq!(block(client(&server).job_log(4)).unwrap(), "line one");
        assert_eq!(store.asked.lock().unwrap()[0].authorization, "");
    }

    #[test]
    fn an_annotated_tag_is_made_in_two_steps() {
        let server = mock::serve(vec![
            (200, "", r#"{"sha": "c1"}"#),
            (201, "", r#"{"sha": "t1"}"#),
            (201, "", "{}"),
        ]);
        block(client(&server).create_tag("v1", "main", "first")).unwrap();
        let asked = server.asked.lock().unwrap().clone();
        assert!(asked[2].line.ends_with("/git/refs"));
        let sent: Value = serde_json::from_str(&asked[2].body).unwrap();
        assert_eq!(
            (sent["ref"].as_str(), sent["sha"].as_str()),
            (Some("refs/tags/v1"), Some("t1"))
        );
    }

    #[test]
    fn comments_become_threads_in_order() {
        let conversation = [json!({"id": 1, "body": "hello", "created_at": "2026-01-02"})];
        let reviews = [
            json!({"id": 2, "body": "", "state": "APPROVED", "submitted_at": "2026-01-04"}),
            json!({"id": 3, "body": "", "state": "COMMENTED", "submitted_at": "2026-01-04"}),
        ];
        let lines = [
            json!({"id": 10, "body": "why?", "path": "a.rs", "line": 3, "created_at": "2026-01-01"}),
            json!({"id": 11, "body": "because", "in_reply_to_id": 10, "path": "a.rs", "created_at": "2026-01-03"}),
        ];
        let mut found = threads(&conversation, &reviews, &lines);
        resolvable(
            &mut found,
            &[json!({"id": "T1", "isResolved": true, "comments": {"nodes": [{"databaseId": 10}]}})],
        );
        assert!(found[0].resolved() && found[0].node == "T1");
        assert!(!found[1].resolvable(), "the conversation is not");
        assert_eq!(found.len(), 3, "an empty comment review says nothing");
        assert_eq!(found[0].id, "10");
        assert_eq!(found[0].notes.len(), 2);
        assert_eq!(found[1].notes[0].body, "hello");
        assert!(found[2].notes[0]
            .body
            .contains(&t!("gh.review_approved").to_string()));
    }

    #[test]
    fn runs_say_their_state_in_the_words_of_the_panel() {
        let state = |status: &str, conclusion: Option<&str>| {
            status_of(&json!({"status": status, "conclusion": conclusion}))
        };
        assert_eq!(state("completed", Some("failure")), "failed");
        assert_eq!(state("completed", Some("success")), "success");
        assert_eq!(state("in_progress", None), "running");
        assert_eq!(state("queued", None), "pending");
        assert!(run_of(&json!({"status": "queued"})).running());
    }

    #[test]
    fn a_file_is_read_at_a_commit_and_the_diff_starts_where_the_branches_parted() {
        let server = mock::serve(vec![
            (200, "", r#"{"merge_base_commit": {"sha": "ba5e01"}}"#),
            (200, "", "fn main() {}\n"),
        ]);
        let api = client(&server);
        assert_eq!(block(api.merge_base("main01", "feed01")).unwrap(), "ba5e01");
        let text = block(api.file("src/(app)/a b.rs", "feed01")).unwrap();
        assert_eq!(text, "fn main() {}\n");
        let asked = server.asked.lock().unwrap().clone();
        assert!(asked[0].line.contains("/compare/main01...feed01?"));
        assert!(asked[1]
            .line
            .ends_with("/contents/src/%28app%29/a%20b.rs?ref=feed01"));
    }

    #[test]
    fn a_file_without_patch_that_changed_is_too_big_to_show() {
        let big = file_of(&json!({"filename": "x", "status": "modified", "changes": 9000}));
        assert!(big.too_large && big.left_out());
        let moved = file_of(
            &json!({"filename": "n", "previous_filename": "o", "status": "renamed", "changes": 0}),
        );
        assert!(moved.renamed_file && !moved.left_out());
        assert!(moved.patch().contains("rename from o\nrename to n"));
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn a_missing_or_wrong_certificate_and_a_wrong_proxy_are_told_not_ignored() {
        let url = "https://git.example.com";
        assert!(Client::with_network(url, "a/b", "t", "", "").is_ok());
        assert!(Client::with_network(url, "a/b", "t", "/no/such.pem", "").is_err());
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.pem");
        std::fs::write(&bad, "not a certificate").unwrap();
        assert!(Client::with_network(url, "a/b", "t", &bad.to_string_lossy(), "").is_err());
        assert!(Client::with_network(url, "a/b", "t", "", "http://proxy.example:3128").is_ok());
        assert!(Client::with_network(url, "a/b", "t", "", "::not a proxy::").is_err());
    }
}
