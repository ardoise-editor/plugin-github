//! What the panel holds.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use ardoise_plugin::ui::DiffLine;

use crate::api::{
    moving, Branch, Check, Discussion, Edited, FileDiff, Job, Line, MergeOptions, MergeRequest,
    NewMergeRequest, NewRelease, Pipeline, Release, Tag, User, Verdict, Wanted, Workflow, METHODS,
};
use crate::diff::Options;
use crate::remote::{Checkout, Project};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    MergeRequests,
    Pipelines,
    Tags,
}

/// Whether the plugin can talk to the server of the project.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Link {
    /// Not looked at yet, or being tried.
    #[default]
    Checking,
    /// No token for this server: one is asked for.
    NoToken,
    /// The project is on another forge: no token is asked for.
    Elsewhere,
    Ready(User),
    /// The token was refused, or can't be used: another one is asked for.
    Failed(String),
    /// The server did not answer: it is tried again, the token stays.
    Unreachable(String),
}

/// The states of pull requests that can be listed.
pub const FILTERS: [&str; 4] = ["opened", "merged", "closed", "all"];

/// Whose pull requests are listed: all, mine, those I am to read.
pub const SCOPES: [&str; 3] = ["everyone", "mine", "review"];

/// What is shown of a pull request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Part {
    /// Its files and the diff of the one picked.
    #[default]
    Files,
    Discussion,
    /// What it says, and its pipelines.
    Overview,
}

/// The two versions of a file: (path, commit at the head), old, new.
pub type Versions = ((String, String), String, String);

/// The line of the diff being commented, and what is written of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spot {
    pub line: Line,
    pub text: String,
}

/// The line as the diff shows it: in the new file, unless it is only in the
/// old one.
pub fn shown_at(old: Option<u64>, new: Option<u64>) -> Option<DiffLine> {
    let (line, old) = new.map(|n| (n, false)).or(old.map(|n| (n, true)))?;
    Some(DiffLine {
        line: u32::try_from(line).ok()?,
        old,
    })
}

/// A pull request on show.
#[derive(Debug, Clone, Default)]
pub struct Shown {
    pub request: MergeRequest,
    pub part: Part,
    pub files: Option<Vec<FileDiff>>,
    /// The file picked, how its diff is read, and the diff.
    pub file: usize,
    /// The folders closed in the tree of the files.
    pub folded: HashSet<String>,
    pub options: Options,
    pub patch: String,
    /// The file the diff is of.
    pub patch_of: Option<FileDiff>,
    /// The file on the disk, when it is what the right side of the diff is.
    pub local: Option<PathBuf>,
    /// The two versions of the file read last.
    pub versions: Option<Versions>,
    pub discussions: Option<Vec<Discussion>>,
    /// Why they could not be read.
    pub talk_error: Option<String>,
    pub pipelines: Vec<Pipeline>,
    /// What others than GitHub Actions say of its head.
    pub checks: Vec<Check>,
    /// What each reviewer said last.
    pub verdicts: Vec<Verdict>,
    /// The commits of the target it does not have.
    pub behind: u64,
    /// Its branch is being updated: the commit it had at its head.
    pub updating: Option<String>,
    /// How it is to be merged, once something was ticked: until then, as it
    /// says itself.
    pub merge: Option<MergeOptions>,
    /// What is being changed in it.
    pub edit: Option<Edited>,
    /// The line being commented.
    pub spot: Option<Spot>,
    /// The comment being written.
    pub comment: String,
    /// The thread being answered, and the answer.
    pub reply: Option<(String, String)>,
}

impl Shown {
    /// The file picked.
    pub fn picked(&self) -> Option<&FileDiff> {
        self.files.as_ref()?.get(self.file)
    }

    /// GitHub is working something out, and will not say when it is done.
    pub fn checking(&self) -> bool {
        self.request.checking || (self.updating.is_some() && self.updating == self.request.sha)
    }

    /// Where a thread is in the diff on show: the file and its line. None
    /// for one that is not on a line, or on a line of an older diff.
    pub fn place(&self, thread: &Discussion) -> Option<(usize, DiffLine)> {
        let position = thread.notes.first()?.position.as_ref()?;
        if position.outdated {
            return None;
        }
        let at = shown_at(position.old_line, position.new_line)?;
        // Named as it is now, on both sides.
        let same = |f: &FileDiff| Some(&f.new_path) == position.new_path.as_ref();
        Some((self.files.as_ref()?.iter().position(same)?, at))
    }

    /// The line commented, as the diff shows it, if it is of the file on show.
    pub fn looked_at(&self) -> Option<DiffLine> {
        let spot = self.spot.as_ref()?;
        (spot.line.new_path == self.picked()?.new_path)
            .then(|| shown_at(spot.line.old, spot.line.new))
            .flatten()
    }
}

/// A run on show.
#[derive(Debug, Clone, Default)]
pub struct Run {
    pub id: u64,
    pub about: Option<Pipeline>,
    pub jobs: Option<Vec<Job>>,
}

#[derive(Debug, Default)]
pub struct State {
    pub workspace: Vec<PathBuf>,
    /// The file in front, or the project picked since.
    pub file: Option<PathBuf>,
    /// The projects open in the editor, and what each is on a server.
    pub projects: Vec<(PathBuf, Option<Checkout>)>,
    /// None: no repository with a remote was found.
    pub checkout: Option<Checkout>,
    pub link: Link,
    pub tab: Tab,
    pub busy: bool,
    /// The last thing said, and whether it is an error.
    pub notice: Option<(String, bool)>,

    /// What was done on the settings page and waits for Apply.
    pub servers: crate::servers::Draft,
    /// The editor keeps the changes of the settings waiting for Apply.
    pub settings_waits: bool,

    /// Typed to connect.
    pub token: String,
    pub address: String,

    pub filter: usize,
    pub scope: usize,
    /// The words looked for, and those being typed.
    pub search: String,
    pub search_typed: String,
    /// For each tab, how many pages of its list are read, and whether there
    /// are more.
    pub pages: [u32; 3],
    pub more: [bool; 3],
    pub requests: Option<Vec<MergeRequest>>,
    /// The list is to be read again, even with a pull request on show.
    pub stale: bool,
    pub shown: Option<Shown>,
    /// The pull request being written, and whether its form is on show.
    pub new: Option<NewMergeRequest>,
    pub new_open: bool,
    /// The form was asked for by a command, before its project was known.
    pub new_asked: bool,
    pub branches: Vec<Branch>,
    /// The branches of the fork a pull request is made from.
    pub fork_branches: Option<(String, Vec<Branch>)>,
    pub default_branch: String,
    /// How its pull requests can be merged, whether GitHub deletes the
    /// branches merged, and the repository it is a fork of.
    pub methods: Vec<&'static str>,
    pub deletes_branches: bool,
    pub parent: Option<Project>,
    /// Who can be asked to read, and the labels: read when a form needs them.
    pub people: Option<Vec<User>>,
    pub labels: Vec<String>,

    pub pipelines: Option<Vec<Pipeline>>,
    pub pipeline: Option<Run>,
    /// The workflows that can be started by hand (none: not read yet), the
    /// one to start, and what it is given.
    pub workflows: Option<Vec<Workflow>>,
    pub run_form: bool,
    pub workflow: Option<u64>,
    pub run_ref: String,
    pub run_values: BTreeMap<String, String>,

    pub tags: Option<Vec<Tag>>,
    pub releases: Vec<Release>,
    pub release_form: Option<NewRelease>,
    /// The tag on show, or the form of a new one.
    pub tag: Option<String>,
    pub tag_form: bool,
    pub tag_name: String,
    pub tag_ref: String,
    pub tag_message: String,
}

impl State {
    /// Forgets what was read of a project (another one is looked at).
    pub fn reset(&mut self) {
        *self = State {
            workspace: std::mem::take(&mut self.workspace),
            file: self.file.take(),
            projects: std::mem::take(&mut self.projects),
            servers: std::mem::take(&mut self.servers),
            settings_waits: self.settings_waits,
            checkout: self.checkout.take(),
            tab: self.tab,
            filter: self.filter,
            scope: self.scope,
            new_asked: self.new_asked,
            ..State::default()
        };
    }

    pub fn host(&self) -> Option<&str> {
        self.checkout.as_ref().map(|c| c.project.host.as_str())
    }

    /// Which pull requests are listed.
    pub fn wanted(&self) -> Wanted {
        Wanted {
            state: FILTERS[self.filter].to_string(),
            mine: SCOPES[self.scope] == "mine",
            review: SCOPES[self.scope] == "review",
            search: self.search.clone(),
            pages: self.pages[Tab::MergeRequests as usize],
        }
    }

    pub fn me(&self) -> &str {
        match &self.link {
            Link::Ready(user) => &user.username,
            _ => "",
        }
    }

    /// How a pull request is merged: as ticked, else the first way allowed.
    pub fn how(&self, shown: &Shown) -> MergeOptions {
        let mut how = shown.merge.clone().unwrap_or_default();
        if how.method.is_empty() {
            how.method = self.methods.first().unwrap_or(&METHODS[0]).to_string();
        }
        how.remove_source |= self.deletes_branches;
        how
    }

    /// The workflow to start.
    pub fn chosen(&self) -> Option<&Workflow> {
        let all = self.workflows.as_ref()?;
        all.iter().find(|w| Some(w.id) == self.workflow)
    }

    /// The projects a pull request can come from: the one on show, then
    /// the other remotes on its server.
    pub fn sources(&self) -> Vec<String> {
        let Some(here) = &self.checkout else {
            return Vec::new();
        };
        let mut all = vec![here.project.path.clone()];
        for remote in &here.remotes {
            if remote.project.host == here.project.host && !all.contains(&remote.project.path) {
                all.push(remote.project.path.clone());
            }
        }
        all
    }

    /// The projects this repository can be looked at as, when there are
    /// several: its remotes, and the one it is a fork of.
    pub fn choices(&self) -> Vec<Project> {
        let mut all: Vec<Project> = Vec::new();
        if let Some(here) = &self.checkout {
            let remotes = here.remotes.iter().map(|r| &r.project);
            for project in remotes.chain(&self.parent).chain([&here.project]) {
                let known = all
                    .iter()
                    .any(|p| p.host == project.host && p.path == project.path);
                if !known {
                    all.push(project.clone());
                }
            }
        }
        all
    }

    /// The pull request to make from the branch checked out.
    pub fn draft(&self) -> NewMergeRequest {
        let branch = self
            .checkout
            .as_ref()
            .and_then(|c| c.branch.clone())
            .filter(|b| *b != self.default_branch)
            .unwrap_or_default();
        // Looking at the project a fork is of: the branch is in the fork.
        let from = self
            .checkout
            .as_ref()
            .and_then(|c| {
                let origin = &c.remotes.first()?.project;
                (origin.host == c.project.host && origin.path != c.project.path)
                    .then(|| origin.path.clone())
            })
            .unwrap_or_default();
        NewMergeRequest {
            from,
            title: title_of(&branch),
            source: branch,
            target: self.default_branch.clone(),
            ..NewMergeRequest::default()
        }
    }

    /// Something shown can still change by itself.
    pub fn pipeline_running(&self) -> bool {
        let list = match self.tab {
            Tab::Pipelines => {
                let shown = self.pipeline.as_ref();
                if shown.is_some_and(|run| run.about.as_ref().is_some_and(Pipeline::running)) {
                    return true;
                }
                self.pipelines.as_deref().unwrap_or_default()
            }
            Tab::MergeRequests => {
                let Some(shown) = &self.shown else {
                    return false;
                };
                if shown.checks.iter().any(|c| moving(&c.status)) {
                    return true;
                }
                shown.pipelines.as_slice()
            }
            Tab::Tags => &[],
        };
        list.iter().any(Pipeline::running)
    }

    /// The server is working out whether the pull request on show can be
    /// merged.
    pub fn checking(&self) -> bool {
        self.tab == Tab::MergeRequests && self.shown.as_ref().is_some_and(Shown::checking)
    }
}

fn epoch(date: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(date)
        .ok()
        .map(|d| d.timestamp())
}

/// How long ago, as the Git panel says it: `il y a 2 h`, `hier`, `2 déc.`
/// (the year too when it is not this one).
pub fn relative_date(date: &str) -> String {
    epoch(date).map_or_else(
        || date.to_string(),
        |then| relative_to(then, chrono::Local::now().timestamp()),
    )
}

fn relative_to(epoch: i64, now: i64) -> String {
    use chrono::{Datelike, TimeZone};
    let ago = now - epoch;
    if (0..60).contains(&ago) {
        return t!("gh.ago_now").to_string();
    }
    if (0..3600).contains(&ago) {
        return t!("gh.ago_minutes", n = ago / 60).to_string();
    }
    let (Some(then), Some(today)) = (
        chrono::Local.timestamp_opt(epoch, 0).single(),
        chrono::Local.timestamp_opt(now, 0).single(),
    ) else {
        return String::new();
    };
    let days = today
        .date_naive()
        .signed_duration_since(then.date_naive())
        .num_days();
    match days {
        0 if ago >= 0 => t!("gh.ago_hours", n = ago / 3600).to_string(),
        1 => t!("gh.yesterday").to_string(),
        _ => {
            let key = format!("gh.month_{}", then.month());
            let month = t!(key.as_str()).to_string();
            let (day, year) = (then.day(), then.year());
            if year == today.year() {
                t!("gh.day_month", day = day, month = month.as_str()).to_string()
            } else {
                t!(
                    "gh.day_month_year",
                    day = day,
                    month = month.as_str(),
                    year = year
                )
                .to_string()
            }
        }
    }
}

/// `feat/add-a-thing` → `Add a thing`.
pub fn title_of(branch: &str) -> String {
    let name = branch.rsplit('/').next().unwrap_or(branch);
    let words = name.replace(['-', '_'], " ");
    let mut chars = words.trim().chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Project;

    #[test]
    fn a_new_merge_request_starts_from_the_branch_checked_out() {
        let mut state = State {
            default_branch: "main".into(),
            checkout: Some(Checkout {
                root: PathBuf::new(),
                project: Project {
                    host: "github.com".into(),
                    path: "a/b".into(),
                    ..Project::default()
                },
                branch: Some("feat/add-a_thing".into()),
                remotes: Vec::new(),
            }),
            ..State::default()
        };
        let new = state.draft();
        assert_eq!(
            (new.source.as_str(), new.target.as_str(), new.title.as_str()),
            ("feat/add-a_thing", "main", "Add a thing")
        );
        // On the default branch there is nothing to propose.
        state.checkout.as_mut().unwrap().branch = Some("main".into());
        assert_eq!(state.draft().source, "");
        assert_eq!(state.draft().title, "");
    }

    #[test]
    fn from_a_fork_a_merge_request_goes_to_the_project_it_is_of() {
        let project = |path: &str| Project {
            host: "github.com".into(),
            path: path.into(),
            ..Project::default()
        };
        let remote = |name: &str, path: &str| crate::remote::Remote {
            name: name.into(),
            url: String::new(),
            project: project(path),
        };
        let mut state = State {
            default_branch: "main".into(),
            parent: Some(project("team/app")),
            checkout: Some(Checkout {
                root: PathBuf::new(),
                project: project("me/app"),
                branch: Some("topic".into()),
                remotes: vec![remote("origin", "me/app")],
            }),
            ..State::default()
        };
        assert_eq!(state.draft().from, "", "within the project on show");
        let paths = |state: &State| {
            let all = state.choices().into_iter();
            all.map(|p| p.path).collect::<Vec<_>>()
        };
        assert_eq!(paths(&state), ["me/app", "team/app"]);
        // The project it is a fork of, without a remote then with one.
        state.checkout.as_mut().unwrap().project = project("team/app");
        assert_eq!(state.draft().from, "me/app");
        state
            .checkout
            .as_mut()
            .unwrap()
            .remotes
            .push(remote("upstream", "team/app"));
        assert_eq!(state.draft().from, "me/app");
        assert_eq!(state.sources(), ["team/app", "me/app"]);
        assert_eq!(paths(&state), ["me/app", "team/app"]);
    }

    #[test]
    fn what_waits_on_the_settings_page_stays_when_the_project_changes() {
        let mut state = State {
            settings_waits: true,
            token: "typed".into(),
            ..State::default()
        };
        state.servers.forget.insert("git.example.com".into());
        state.reset();
        assert!(state.settings_waits && state.token.is_empty());
        assert_eq!(state.servers.pending(), 1);
    }

    #[test]
    fn a_date_is_said_as_the_git_panel_says_it() {
        rust_i18n::set_locale("en");
        let now = epoch("2026-12-07T12:00:00Z").unwrap();
        let said = |date: &str| relative_to(epoch(date).unwrap(), now);
        assert_eq!(said("2026-12-07T11:59:30Z"), "just now");
        assert_eq!(said("2026-12-07T11:30:00.123Z"), "30 min ago");
        assert_eq!(said("2026-12-03T12:00:00Z"), "Dec 3");
        assert_eq!(said("2025-12-03T12:00:00Z"), "Dec 3, 2025");
        assert_eq!(relative_date("not a date"), "not a date");
    }
}
