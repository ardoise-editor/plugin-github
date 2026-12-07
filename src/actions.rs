//! What is asked of GitHub: reading what is on show, and what the controls of
//! the panel do.

use std::future::Future;

use ardoise_plugin::protocol::{TreeAction, UiEvent};

use crate::api::{Client, Edited, Error, FileDiff, Line, MergeOptions, MergeRequest, NewRelease};
use crate::diff::{self, Options};
use crate::state::{Link, Part, Run, Shown, Spot, State, Tab, Versions};
use crate::state::{FILTERS, SCOPES};
use crate::{lock, Ctx, Ticket};

/// Reads what the tab on show needs.
pub async fn read(ctx: &Ctx, client: &Client, ticket: Ticket) -> Result<(), Error> {
    let tab = ctx.with(|s| s.tab);
    let shown = async {
        match tab {
            Tab::MergeRequests => read_requests(ctx, client, ticket).await,
            Tab::Pipelines => read_pipelines(ctx, client, ticket).await,
            Tab::Tags => read_tags(ctx, client, ticket).await,
        }
    };
    let (project, shown) = tokio::join!(read_project(ctx, client, ticket), shown);
    let editing = |s: &mut State| s.shown.as_ref().is_some_and(|m| m.edit.is_some());
    if ctx.with(|s| s.new_open || editing(s)) {
        read_people(ctx);
        read_fork(ctx);
    }
    project.and(shown)
}

/// What the forms need to know of the project, once.
async fn read_project(ctx: &Ctx, client: &Client, ticket: Ticket) -> Result<(), Error> {
    if ctx.with(|s| !s.default_branch.is_empty()) {
        return Ok(());
    }
    let (project, branches) = tokio::join!(client.project(), client.branches());
    let (project, branches) = (project?, branches.unwrap_or_default());
    ctx.read(ticket, |s| {
        s.methods = project.methods;
        s.deletes_branches = project.deletes_branches;
        let here = s.checkout.as_ref().map(|c| c.project.clone());
        s.parent = here
            .zip(project.parent)
            .map(|(here, path)| crate::remote::Project { path, ..here });
        s.default_branch = project.default_branch.unwrap_or_default();
        s.branches = branches;
        // A form opened before the branches were known.
        if s.new.as_ref().is_some_and(|n| n.target.is_empty()) {
            let target = s.default_branch.clone();
            if let Some(new) = &mut s.new {
                if new.from.is_empty() && new.source == target {
                    new.source.clear();
                    new.title.clear();
                }
                new.target = target;
            }
        }
    });
    Ok(())
}

async fn read_requests(ctx: &Ctx, client: &Client, ticket: Ticket) -> Result<(), Error> {
    let (wanted, shown, listed) = ctx.with(|s| {
        let shown = s.shown.as_ref().map(|m| m.request.iid);
        // Beside a pull request, the list is read when it may be another.
        let listed = shown.is_none() || s.stale || s.requests.is_none();
        (s.wanted(), shown, listed)
    });
    let one = async {
        match shown {
            Some(iid) => read_request(ctx, client, ticket, iid).await,
            None => Ok(()),
        }
    };
    let list = async {
        if !listed {
            return Ok(());
        }
        let (found, more) = client.merge_requests(&wanted).await?;
        ctx.read(ticket, |s| {
            // Something else may have been asked for meanwhile.
            if s.wanted() == wanted {
                s.requests = Some(found);
                s.more[Tab::MergeRequests as usize] = more;
                s.stale = false;
            }
        });
        ctx.render();
        Ok(())
    };
    let (one, list) = tokio::join!(one, list);
    one.and(list)
}

async fn read_pipelines(ctx: &Ctx, client: &Client, ticket: Ticket) -> Result<(), Error> {
    let (id, pages) = ctx.with(|s| {
        let id = s.pipeline.as_ref().map(|run| run.id);
        (id, s.pages[Tab::Pipelines as usize])
    });
    let one = async {
        let Some(id) = id else {
            return Ok(());
        };
        let (about, jobs) = tokio::join!(client.pipeline(id), client.jobs(id));
        let jobs = jobs?;
        ctx.read(ticket, |s| {
            if let Some(run) = s.pipeline.as_mut().filter(|run| run.id == id) {
                run.about = about.ok();
                run.jobs = Some(jobs);
            }
        });
        ctx.render();
        Ok(())
    };
    let list = async {
        let (found, more) = client.pipelines(pages).await?;
        ctx.read(ticket, |s| {
            s.pipelines = Some(found);
            s.more[Tab::Pipelines as usize] = more;
        });
        Ok(())
    };
    let (one, list, ()) = tokio::join!(one, list, read_workflows(ctx, client, ticket));
    one.and(list)
}

/// The workflows that can be started by hand, for the form, once.
async fn read_workflows(ctx: &Ctx, client: &Client, ticket: Ticket) {
    let (wanted, branch) = ctx.with(|s| {
        let wanted = s.run_form && s.workflows.is_none();
        (wanted, s.default_branch.clone())
    });
    if !wanted {
        return;
    }
    // One can be started only if its file is on the default branch.
    let branch = if branch.is_empty() {
        let project = client.project().await;
        let known = project.ok().and_then(|p| p.default_branch);
        known.unwrap_or_default()
    } else {
        branch
    };
    let found = client.workflows(&branch).await.unwrap_or_default();
    ctx.read(ticket, |s| {
        // The one picked stays, if it is still there.
        if !found.iter().any(|w| Some(w.id) == s.workflow) {
            s.workflow = found.first().map(|w| w.id);
            s.run_values.clear();
        }
        s.workflows = Some(found);
        if s.run_ref.is_empty() {
            s.run_ref = branch;
        }
    });
    ctx.render();
}

async fn read_tags(ctx: &Ctx, client: &Client, ticket: Ticket) -> Result<(), Error> {
    let pages = ctx.with(|s| s.pages[Tab::Tags as usize]);
    let (tags, releases) = tokio::join!(client.tags(pages), client.releases());
    let (tags, more) = tags?;
    ctx.read(ticket, |s| {
        s.tags = Some(tags);
        s.more[Tab::Tags as usize] = more;
        // No right to see them: the tags alone.
        s.releases = releases.unwrap_or_default();
    });
    Ok(())
}

/// Each part is shown as soon as it is known; only what the pull request is
/// and its files are needed.
async fn read_request(ctx: &Ctx, client: &Client, ticket: Ticket, iid: u64) -> Result<(), Error> {
    let keep = |f: &mut dyn FnMut(&mut Shown)| {
        ctx.read(ticket, |s| {
            if let Some(shown) = s.shown.as_mut().filter(|m| m.request.iid == iid) {
                f(shown);
            }
        });
        ctx.render();
    };
    let request = client.merge_request(iid).await?;
    keep(&mut |shown| shown.request = request.clone());
    let files = async {
        let mut files = client.diffs(iid).await?;
        // In the order of the tree: by folder, those of the top one first.
        files.sort_by(|a, b| (a.dir(), a.name()).cmp(&(b.dir(), b.name())));
        let mut other = false;
        keep(&mut |shown| {
            other = shown.files.as_ref() != Some(&files);
            if other {
                // The file picked stays, if it is still there.
                let path = shown.picked().map(|f| f.new_path.clone());
                shown.file = files
                    .iter()
                    .position(|f| Some(&f.new_path) == path.as_ref())
                    .unwrap_or(0);
                shown.files = Some(files.clone());
            }
        });
        if other {
            show_file(ctx);
        }
        Ok(())
    };
    let talk = async {
        let found = client.discussions(iid).await;
        keep(&mut |shown| match &found {
            Ok((threads, verdicts)) => {
                shown.discussions = Some(threads.clone());
                shown.verdicts.clone_from(verdicts);
                shown.talk_error = None;
            }
            Err(error) => shown.talk_error = Some(error.to_string()),
        });
    };
    let sha = request.sha.clone().unwrap_or_default();
    // A repository without Actions, or no right to see them: none.
    let runs = async {
        let found = client.commit_pipelines(&sha).await.unwrap_or_default();
        keep(&mut |shown| shown.pipelines = found.clone());
    };
    let checks = async {
        let found = client.checks(&sha).await;
        keep(&mut |shown| shown.checks = found.clone());
    };
    let behind = async {
        if request.state == "opened" {
            let found = client.behind(&request.target_branch, &sha).await;
            keep(&mut |shown| shown.behind = *found.as_ref().unwrap_or(&0));
        }
    };
    let (files, (), (), (), ()) = tokio::join!(files, talk, runs, checks, behind);
    files
}

/// Does something on the server: the panel waits, says how it went, and
/// reads again what it shows.
fn act<F, Fut>(ctx: &Ctx, done: String, op: F)
where
    F: FnOnce(Client) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), Error>> + Send,
{
    // One thing at a time, on the project on show now.
    let project = ctx.with(|s| {
        let project = s.checkout.as_ref().map(|c| c.project.clone());
        let project = project.filter(|_| !s.busy)?;
        s.busy = true;
        s.notice = None;
        Some(project)
    });
    let Some(project) = project else {
        return;
    };
    let ctx = ctx.clone();
    let generation = ctx.now();
    ctx.render();
    tokio::spawn(async move {
        let result = match ctx.client_of(project).await {
            Some(Ok(client)) => op(client).await,
            Some(Err(error)) => Err(error),
            None => Err(Error::Unauthorized),
        };
        ctx.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ctx.answer(generation, |s| {
            s.busy = false;
            s.stale = true;
            s.notice = Some(match &result {
                Ok(()) => (done, false),
                Err(error) => (error.to_string(), true),
            });
        });
        ctx.load().await;
    });
}

/// Changes the pull request `iid` if it is still the one on show.
fn on_shown(ctx: &Ctx, generation: u64, iid: u64, f: impl FnOnce(&mut Shown)) {
    ctx.answer(generation, |s| {
        if let Some(shown) = s.shown.as_mut().filter(|m| m.request.iid == iid) {
            f(shown);
        }
    });
}

/// Reads again in the background, after the panel is drawn as it is now.
fn reload(ctx: &Ctx) {
    ctx.render();
    let ctx = ctx.clone();
    tokio::spawn(async move { ctx.load().await });
}

/// Who can be asked to read and the labels, for a form, once.
fn read_people(ctx: &Ctx) {
    if ctx.with(|s| s.people.is_some()) {
        return;
    }
    let (ctx, generation) = (ctx.clone(), ctx.now());
    tokio::spawn(async move {
        let Some(Ok(client)) = ctx.client().await else {
            return;
        };
        let (people, labels) = tokio::join!(client.people(), client.labels());
        ctx.answer(generation, |s| {
            s.people = Some(people.unwrap_or_default());
            s.labels = labels.unwrap_or_default();
        });
        ctx.render();
    });
}

/// The branches of the fork a pull request is being made from.
fn read_fork(ctx: &Ctx) {
    let from = ctx.with(|s| {
        let from = s.new.as_ref()?.from.clone();
        let known = s.fork_branches.as_ref().is_some_and(|(of, _)| *of == from);
        (!from.is_empty() && !known).then_some(from)
    });
    let Some(from) = from else {
        return;
    };
    let (ctx, generation) = (ctx.clone(), ctx.now());
    tokio::spawn(async move {
        let Some(Ok(client)) = ctx.client().await else {
            return;
        };
        let found = client.of(&from).branches().await;
        ctx.answer(generation, |s| match found {
            Ok(found) => s.fork_branches = Some((from, found)),
            Err(error) => s.notice = Some((error.to_string(), true)),
        });
        ctx.render();
    });
}

/// Checks out the branch of the pull request on show.
fn take_branch(ctx: &Ctx) {
    let asked = ctx.with(|s| {
        let here = s.checkout.clone()?;
        let request = &s.shown.as_ref()?.request;
        let branch = request
            .same_repository
            .then(|| request.source_branch.clone());
        let asked = (here, request.iid, branch);
        if s.busy {
            return None;
        }
        s.busy = true;
        s.notice = None;
        Some(asked)
    });
    let Some((here, iid, branch)) = asked else {
        return;
    };
    ctx.render();
    let (ctx, generation) = (ctx.clone(), ctx.now());
    tokio::spawn(async move {
        let done = tokio::task::spawn_blocking(move || here.take(iid, branch.as_deref()))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        ctx.answer(generation, |s| {
            s.busy = false;
            s.notice = Some(match done {
                Ok(name) => (t!("gh.taken", name = name.as_str()).to_string(), false),
                Err(why) => (t!("gh.take_failed", why = why.as_str()).to_string(), true),
            });
        });
        // The branch checked out is another one, and the files with it.
        ctx.follow().await;
        show_file(&ctx);
    });
}

/// Opens a pull request in the panel.
fn open_request(ctx: &Ctx, iid: u64) {
    ctx.with(|s| {
        let found = s
            .requests
            .as_ref()
            .and_then(|all| all.iter().find(|m| m.iid == iid))
            .cloned();
        if let Some(request) = found {
            // The source branch is deleted only when the box is ticked: it
            // may be one that lives on (`develop` into `main`).
            s.shown = Some(Shown {
                request,
                ..Shown::default()
            });
            s.new_open = false;
            s.notice = None;
        }
    });
    reload(ctx);
}

/// Shows the diff of the file picked: the server's own at once; git's, from
/// the two versions of the file, when it is read otherwise or was left out.
fn show_file(ctx: &Ctx) {
    let asked = ctx.with(|s| {
        let here = s.checkout.clone()?;
        let shown = s.shown.as_mut()?;
        let file = shown.picked()?.clone();
        let usual = shown.options == Options::default();
        // Another file, or the server's diff again.
        if usual || shown.patch_of.as_ref() != Some(&file) {
            shown.patch = file.patch();
            shown.patch_of = Some(file.clone());
            shown.local = None;
        }
        let refs = shown.request.commits();
        let versions = shown.versions.clone();
        Some((here, file, shown.options, refs, versions))
    });
    ctx.render();
    let Some((here, file, options, Some(refs), versions)) = asked else {
        return;
    };
    let (ctx, generation) = (ctx.clone(), ctx.now());
    tokio::spawn(async move {
        let patch = if options != Options::default() || file.left_out() {
            let read = read_again(&ctx, &file, options, &refs, versions).await;
            Some(read)
        } else {
            None
        };
        let (path, head) = (file.new_path.clone(), refs.1);
        let local = tokio::task::spawn_blocking(move || here.file_as_in(&path, &head))
            .await
            .ok()
            .flatten();
        ctx.answer(generation, |s| {
            let Some(shown) = s.shown.as_mut() else {
                return;
            };
            // Another file or another reading was asked for meanwhile.
            if shown.picked() != Some(&file) || shown.options != options {
                return;
            }
            shown.local = local;
            match patch {
                Some(Ok(patch)) => shown.patch = patch,
                Some(Err(why)) => s.notice = Some((why, true)),
                None => {}
            }
        });
        ctx.render();
    });
}

/// The diff of a file made from its two versions (kept for the next reading).
async fn read_again(
    ctx: &Ctx,
    file: &FileDiff,
    options: Options,
    (base, head): &(String, String),
    versions: Option<Versions>,
) -> Result<String, String> {
    let of = (file.new_path.clone(), head.clone());
    let (old, new) = match versions.filter(|(known, _, _)| *known == of) {
        Some((_, old, new)) => (old, new),
        None => {
            let client = match ctx.client().await {
                Some(client) => client.map_err(|e| e.to_string())?,
                None => return Err(Error::Unauthorized.to_string()),
            };
            let mut old = String::new();
            if !file.new_file {
                // The diff is from where the branches parted, not from what
                // the target is now.
                let parted = client
                    .merge_base(base, head)
                    .await
                    .map_err(|e| e.to_string())?;
                old = client
                    .file(&file.old_path, &parted)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let mut new = String::new();
            if !file.deleted_file {
                new = client
                    .file(&file.new_path, head)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ctx.with(|s| {
                if let Some(shown) = &mut s.shown {
                    shown.versions = Some((of, old.clone(), new.clone()));
                }
            });
            (old, new)
        }
    };
    let file = file.clone();
    tokio::task::spawn_blocking(move || diff::between(&file, &old, &new, options))
        .await
        .map_err(|e| e.to_string())?
}

/// What the toolbar of the diff asks: the next or previous file, or the file
/// opened in the editor.
fn navigate(ctx: &Ctx, way: &str) {
    if way == "open" {
        let found = ctx.with(|s| {
            let path = s.shown.as_ref()?.picked()?.new_path.clone();
            let file = s.checkout.as_ref()?.file(&path);
            if file.is_none() {
                s.notice = Some((
                    t!("gh.file_not_here", file = path.as_str()).to_string(),
                    true,
                ));
            }
            file
        });
        match found {
            Some(file) => {
                let host = ctx.host.clone();
                // The editor answers: not on the thread that reads what it says.
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = host.open_file(file, None) {
                        host.error(e.message);
                    }
                });
            }
            None => ctx.render(),
        }
        return;
    }
    ctx.with(|s| {
        if let Some(shown) = &mut s.shown {
            let count = shown.files.as_ref().map_or(0, Vec::len);
            shown.file = if way == "prev" {
                shown.file.saturating_sub(1)
            } else {
                (shown.file + 1).min(count.saturating_sub(1))
            };
        }
    });
    show_file(ctx);
}

/// The log of a job as a terminal would leave it: without the codes that
/// color it and what a progress bar wrote over.
pub fn plain(log: &str) -> String {
    let mut text = String::with_capacity(log.len());
    let mut chars = log.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            text.push(c);
        } else if chars.next() == Some('[') {
            // `ESC [ … letter`.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let last = line.split('\r').rfind(|part| !part.is_empty());
        out.push_str(last.unwrap_or_default());
        out.push('\n');
    }
    out
}

fn show_log(ctx: &Ctx, job: u64) {
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let Some(Ok(client)) = ctx.client().await else {
            return;
        };
        match client.job_log(job).await {
            Ok(log) => {
                let host = ctx.host.clone();
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = host.open_text(format!("job-{job}.log"), plain(&log), "log") {
                        host.error(e.message);
                    }
                });
            }
            Err(error) => {
                ctx.with(|s| s.notice = Some((error.to_string(), true)));
                ctx.render();
            }
        }
    });
}

/// Keeps the token typed for the server of the project, and tries it. With
/// no token typed, the one known is tried at the address typed.
fn connect(ctx: &Ctx) {
    let typed = ctx.with(|s| {
        let project = s.checkout.as_ref()?.project.clone();
        let token = s.token.trim().to_string();
        let address = s.address.trim().trim_end_matches('/').to_string();
        Some((project, token, address))
    });
    let Some((project, token, address)) = typed else {
        return;
    };
    let (ctx, generation) = (ctx.clone(), ctx.now());
    tokio::spawn(async move {
        let store = ctx.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            let mut store = lock(&store);
            let key = store.key(&project);
            if token.is_empty() && store.token(&key).is_empty() {
                return Err(t!("gh.token_missing").to_string());
            }
            if !token.is_empty() {
                store.set_token(&key, &token);
            }
            if let Some(server) = store.servers.get_mut(&key) {
                server.address = address;
            }
            store.save()
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        ctx.answer(generation, |s| match kept {
            Ok(()) => {
                s.token.clear();
                s.notice = None;
                s.link = Link::Checking;
            }
            Err(error) => s.notice = Some((error, true)),
        });
        ctx.render_settings();
        ctx.render();
        if ctx.with(|s| s.link == Link::Checking) {
            ctx.connect().await;
        }
    });
}

/// The pull request on show as it was seen, and how it is to be merged: what
/// is confirmed is done to it, not to what came since.
#[derive(Clone)]
struct Seen {
    request: MergeRequest,
    how: MergeOptions,
    /// My approval, if I gave one.
    approval: Option<u64>,
    /// What is written in the discussion: the words of a review.
    words: String,
}

fn seen(s: &State) -> Option<Seen> {
    let shown = s.shown.as_ref()?;
    let mine = shown.verdicts.iter().find(|v| v.user == s.me());
    Some(Seen {
        approval: mine.filter(|v| v.approved).map(|v| v.review),
        words: shown.comment.clone(),
        request: shown.request.clone(),
        how: s.how(shown),
    })
}

/// What is asked before something that cannot be undone, or that others see.
fn question(s: &State, action: &str) -> String {
    if let Some(name) = action.strip_prefix("tag:delete:") {
        return t!("gh.ask_tag_delete", name = name).to_string();
    }
    if let Some(name) = action.strip_prefix("release:delete:") {
        return t!("gh.ask_release_delete", name = name).to_string();
    }
    if let Some(id) = action.strip_prefix("pipeline:delete:") {
        return t!("gh.ask_pipeline_delete", id = id).to_string();
    }
    let Some(shown) = &s.shown else {
        return String::new();
    };
    let iid = shown.request.iid;
    let target = shown.request.target_branch.as_str();
    match action {
        "mr:merge" => {
            let mut said = t!("gh.ask_merge", iid = iid, target = target).to_string();
            // How it is merged was chosen in a menu: said here.
            for option in crate::ui::merge_options(s, shown) {
                if option.on {
                    said.push_str(&format!("\n• {}", option.label));
                }
            }
            said
        }
        "mr:update" => t!("gh.ask_update", iid = iid, target = target).to_string(),
        _ => t!("gh.ask_close", iid = iid).to_string(),
    }
}

/// The list of the tab is another one: read from its first page.
fn list_again(ctx: &Ctx) {
    ctx.with(|s| {
        s.requests = None;
        s.pages[Tab::MergeRequests as usize] = 1;
        s.notice = None;
    });
    reload(ctx);
}

pub fn event(ctx: &Ctx, event: &UiEvent) {
    let action = event.action.as_str();
    let text = event.text().unwrap_or_default().to_string();
    let checked = event.checked().unwrap_or_default();

    // What cannot be undone asks first, in a popin of the editor.
    if let Some(rest) = action.strip_prefix("confirm:") {
        let (asked, before) = ctx.with(|s| (question(s, rest), seen(s)));
        let generation = ctx.now();
        // Another project came meanwhile: the answer was not about it.
        if ctx.host.confirm(asked).unwrap_or(false) && ctx.now() == generation {
            confirmed(ctx, rest, before);
        }
        return;
    }

    // Another of the projects open: followed as a file of it would be.
    if let Some(path) = action.strip_prefix("project:open:") {
        ctx.with(|s| {
            let mut folders = s.projects.iter().map(|(folder, _)| folder);
            if let Some(folder) = folders.find(|f| f.to_string_lossy() == path) {
                s.file = Some(folder.clone());
            }
        });
        let ctx = ctx.clone();
        tokio::spawn(async move { ctx.follow().await });
        return;
    }
    // This repository looked at as another project: a fork, or the one it is
    // of. Kept for the next time.
    if let Some(path) = action.strip_prefix("project:as:") {
        let picked = ctx.with(|s| {
            let project = s.choices().into_iter().find(|p| p.path == path)?;
            let root = s.checkout.as_ref()?.root.to_string_lossy().into_owned();
            Some((root, project))
        });
        if let Some((root, project)) = picked {
            let kept = {
                let mut store = lock(&ctx.store);
                store.picked.insert(root, project);
                store.save()
            };
            if let Err(error) = kept {
                ctx.with(|s| s.notice = Some((error, true)));
            }
            let ctx = ctx.clone();
            tokio::spawn(async move { ctx.follow().await });
        }
        return;
    }
    if let Some(tag) = action.strip_prefix("tag:browse:") {
        if let Some(page) = project_page(ctx) {
            let tag = crate::api::encode(tag);
            ctx.host.open_url(format!("{page}/tree/{tag}"));
        }
        return;
    }
    if let Some(url) = action.strip_prefix("open:") {
        ctx.host.open_url(url);
        return;
    }
    // What a workflow is given.
    if let Some(name) = action.strip_prefix("run_value:") {
        let ticked = event.checked();
        let value = ticked.map_or(text, |on| on.to_string());
        let typed = ctx.with(|s| {
            s.run_values.insert(name.to_string(), value);
            let asked = s
                .chosen()
                .and_then(|w| w.inputs.iter().find(|i| i.name == name));
            asked.is_some_and(|i| i.kind == crate::api::InputKind::Text)
        });
        // A field is not drawn again at each key typed.
        if !typed {
            ctx.render();
        }
        return;
    }
    if form_event(ctx, action, &text) {
        return;
    }

    match action {
        // Fields: kept as they are typed.
        "token" => ctx.with(|s| s.token = text),
        "address" => ctx.with(|s| s.address = text),
        "connect" => connect(ctx),
        "refresh" => {
            let ready = ctx.with(|s| {
                s.notice = None;
                s.stale = true;
                // The branches and the people are read again too.
                s.default_branch.clear();
                s.fork_branches = None;
                s.people = None;
                s.workflows = None;
                matches!(s.link, Link::Ready(_))
            });
            if ready {
                reload(ctx);
            } else {
                ctx.with(|s| s.link = Link::Checking);
                ctx.render();
                let ctx = ctx.clone();
                tokio::spawn(async move { ctx.connect().await });
            }
        }
        "tab:mrs" | "tab:pipelines" | "tab:tags" => {
            ctx.with(|s| {
                s.tab = match action {
                    "tab:pipelines" => Tab::Pipelines,
                    "tab:tags" => Tab::Tags,
                    _ => Tab::MergeRequests,
                };
                s.notice = None;
            });
            reload(ctx);
        }
        "dismiss" => {
            ctx.with(|s| s.notice = None);
            ctx.render();
        }
        "settings:open" => ctx.host.show_panel(crate::SETTINGS),
        "project:link" => {
            let Some(page) = project_page(ctx) else {
                return;
            };
            ctx.host.copy(page);
            ctx.with(|s| s.notice = Some((t!("gh.link_copied").to_string(), false)));
            ctx.render();
        }

        "project:browse" => {
            if let Some(page) = project_page(ctx) {
                ctx.host.open_url(page);
            }
        }
        // The rest of the list of the tab.
        "more" => {
            ctx.with(|s| {
                let pages = &mut s.pages[s.tab as usize];
                *pages = (*pages).max(1) + 1;
                s.stale = true;
            });
            reload(ctx);
        }

        // Pull requests
        "filter" | "scope" => {
            ctx.with(|s| {
                let at = |all: &[&str]| {
                    all.iter()
                        .position(|f| crate::ui::filter_label(f) == text)
                        .unwrap_or(0)
                };
                if action == "filter" {
                    s.filter = at(&FILTERS);
                } else {
                    s.scope = at(&SCOPES);
                }
            });
            list_again(ctx);
        }
        "search" => ctx.with(|s| s.search_typed = text),
        "search:go" => {
            ctx.with(|s| s.search = s.search_typed.trim().to_string());
            list_again(ctx);
        }
        "mrs" => {
            if let Ok(iid) = text.parse() {
                open_request(ctx, iid);
            }
        }
        "part:files" | "part:discussion" | "part:overview" => {
            ctx.with(|s| {
                if let Some(shown) = &mut s.shown {
                    shown.part = match action {
                        "part:discussion" => Part::Discussion,
                        "part:overview" => Part::Overview,
                        _ => Part::Files,
                    };
                }
            });
            ctx.render();
        }
        "mr:new" => {
            ctx.with(|s| {
                s.notice = None;
                s.new_open = true;
                // What was typed in a form left for a pull request stays.
                if s.new.is_none() {
                    s.new = Some(s.draft());
                }
            });
            ctx.render();
            read_people(ctx);
            read_fork(ctx);
        }
        "mr:cancel" => {
            ctx.with(|s| {
                s.new = None;
                s.new_open = false;
            });
            ctx.render();
        }
        "new_from" => {
            ctx.with(|s| {
                let here = s.checkout.as_ref().map(|c| c.project.path.clone());
                if let Some(new) = &mut s.new {
                    new.from = if Some(&text) == here.as_ref() {
                        String::new()
                    } else {
                        text
                    };
                    new.source.clear();
                }
            });
            ctx.render();
            read_fork(ctx);
        }
        "new_source" => {
            ctx.with(|s| {
                if let Some(new) = &mut s.new {
                    // The title follows the branch while it is the one made
                    // from it.
                    if new.title == crate::state::title_of(&new.source) {
                        new.title = crate::state::title_of(&text);
                    }
                    new.source = text;
                }
            });
            ctx.render();
        }
        "new_draft" => {
            ctx.with(|s| {
                if let Some(new) = &mut s.new {
                    new.draft = checked;
                }
            });
            ctx.render();
        }
        "mr:create" => {
            let Some(new) = ctx.with(|s| s.new.clone()) else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.mr_created").to_string(),
                move |client| async move {
                    let request = client.create(&new).await?;
                    // The form stays when GitHub refuses, with what was typed.
                    ctx2.answer(generation, |s| {
                        s.new = None;
                        s.new_open = false;
                        s.shown = Some(Shown {
                            request: request.clone(),
                            ..Shown::default()
                        });
                    });
                    client.around(&request, &new.reviewers, &new.labels).await
                },
            );
        }
        "mr:link" | "mr:browse" => {
            // From the menu of a row of the list, or of the one on show.
            let row = event
                .value
                .as_ref()
                .and_then(|v| v["item"].as_str()?.parse::<u64>().ok());
            let url = ctx.with(|s| match row {
                Some(iid) => s
                    .requests
                    .as_ref()?
                    .iter()
                    .find(|m| m.iid == iid)
                    .map(|m| m.web_url.clone()),
                None => s.shown.as_ref().map(|m| m.request.web_url.clone()),
            });
            if action == "mr:browse" {
                if let Some(url) = url {
                    ctx.host.open_url(url);
                }
            } else if let Some(url) = url {
                ctx.host.copy(url);
                ctx.with(|s| s.notice = Some((t!("gh.link_copied").to_string(), false)));
                ctx.render();
            }
        }
        "mr_files" => {
            let Some((row, how)) = event.tree_item() else {
                return;
            };
            if let Some(at) = row.strip_prefix("f:").and_then(|at| at.parse().ok()) {
                ctx.with(|s| {
                    if let Some(shown) = &mut s.shown {
                        shown.file = at;
                    }
                });
                show_file(ctx);
            } else if let (Some(dir), TreeAction::Click | TreeAction::Toggle) =
                (row.strip_prefix("d:"), how)
            {
                ctx.with(|s| {
                    if let Some(shown) = &mut s.shown {
                        if !shown.folded.remove(dir) {
                            shown.folded.insert(dir.to_string());
                        }
                    }
                });
                ctx.render();
            }
        }
        "pdiff:nav" => navigate(ctx, &text),
        "pdiff:opts" => {
            let value = event.value.clone().unwrap_or_default();
            ctx.with(|s| {
                if let Some(shown) = &mut s.shown {
                    let how = &mut shown.options;
                    how.ignore_blanks = value["ignore_blanks"]
                        .as_bool()
                        .unwrap_or(how.ignore_blanks);
                    how.context = value["context"]
                        .as_u64()
                        .map_or(how.context, |n| u32::try_from(n).unwrap_or(u32::MAX));
                }
            });
            show_file(ctx);
        }
        // A click on the number of a line: commented, or left.
        "pdiff:comment" => {
            let value = event.value.clone().unwrap_or_default();
            ctx.with(|s| {
                let Some(shown) = &mut s.shown else {
                    return;
                };
                let Some(file) = shown.picked() else {
                    return;
                };
                let (old, new) = (value["old"].as_u64(), value["new"].as_u64());
                if !file.has_line(old, new) {
                    s.notice = Some((t!("gh.line_not_in_diff").to_string(), true));
                    return;
                }
                let line = Line {
                    old_path: file.old_path.clone(),
                    new_path: file.new_path.clone(),
                    old,
                    new,
                };
                shown.spot = match shown.spot.take() {
                    Some(spot) if spot.line == line => None,
                    // What was written follows to the line it was meant for.
                    Some(spot) => Some(Spot { line, ..spot }),
                    None => Some(Spot {
                        line,
                        text: String::new(),
                    }),
                };
            });
            ctx.render();
        }
        "spot" => ctx.with(|s| {
            if let Some(spot) = s.shown.as_mut().and_then(|m| m.spot.as_mut()) {
                spot.text = text;
            }
        }),
        "spot:close" => {
            ctx.with(|s| {
                if let Some(shown) = &mut s.shown {
                    shown.spot = None;
                }
            });
            ctx.render();
        }
        "spot:send" => {
            let said = ctx.with(|s| {
                let shown = s.shown.as_ref()?;
                let spot = shown.spot.clone()?;
                let sha = shown.request.sha.clone()?;
                (!spot.text.trim().is_empty()).then_some((shown.request.iid, sha, spot))
            });
            let Some((iid, sha, spot)) = said else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.comment_sent").to_string(),
                move |client| async move {
                    let body = spot.text.trim();
                    client.comment_line(iid, &sha, &spot.line, body).await?;
                    on_shown(&ctx2, generation, iid, |shown| {
                        if let Some(now) = shown.spot.as_mut().filter(|now| now.text == spot.text) {
                            now.text.clear();
                        }
                    });
                    Ok(())
                },
            );
        }
        "mr:approve" | "mr:request_changes" => {
            let Some(Seen { request, words, .. }) = ctx.with(|s| seen(s)) else {
                return;
            };
            let approve = action == "mr:approve";
            if !approve && words.trim().is_empty() {
                return;
            }
            let (event, done) = if approve {
                ("APPROVE", t!("gh.approved"))
            } else {
                ("REQUEST_CHANGES", t!("gh.changes_requested"))
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(ctx, done.to_string(), move |client| async move {
                let (iid, sha) = (request.iid, request.sha.unwrap_or_default());
                client.review(iid, &sha, event, words.trim()).await?;
                on_shown(&ctx2, generation, iid, |shown| {
                    if shown.comment == words {
                        shown.comment.clear();
                    }
                });
                Ok(())
            });
        }
        "mr:unapprove" => {
            let Some(Seen {
                request,
                approval: Some(review),
                ..
            }) = ctx.with(|s| seen(s))
            else {
                return;
            };
            act(
                ctx,
                t!("gh.unapproved").to_string(),
                move |client| async move {
                    let why = t!("gh.unapproved").to_string();
                    client.dismiss(request.iid, review, &why).await
                },
            );
        }
        "mr:reopen" | "mr:ready" | "mr:draft" => {
            let Some(Seen { request, .. }) = ctx.with(|s| seen(s)) else {
                return;
            };
            let what = action.to_string();
            act(ctx, t!("gh.done").to_string(), move |client| async move {
                if what == "mr:reopen" {
                    client.set_open(request.iid, true).await
                } else {
                    client.set_draft(&request.node_id, what == "mr:draft").await
                }
            });
        }
        "mr:take" => take_branch(ctx),
        "mr:edit" => {
            ctx.with(|s| {
                if let Some(shown) = &mut s.shown {
                    let m = &shown.request;
                    shown.edit = Some(Edited {
                        title: m.title.clone(),
                        description: m.description.clone().unwrap_or_default(),
                        target: m.target_branch.clone(),
                        reviewers: m.reviewers.clone(),
                        labels: m.labels.clone(),
                    });
                    shown.part = Part::Overview;
                }
            });
            ctx.render();
            read_people(ctx);
        }
        "edit:cancel" => {
            ctx.with(|s| {
                if let Some(shown) = &mut s.shown {
                    shown.edit = None;
                }
            });
            ctx.render();
        }
        "edit:save" => {
            let asked = ctx.with(|s| {
                let shown = s.shown.as_ref()?;
                Some((shown.request.clone(), shown.edit.clone()?))
            });
            let Some((before, to)) = asked.filter(|(_, to)| !to.title.trim().is_empty()) else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(ctx, t!("gh.done").to_string(), move |client| async move {
                client.edit(&before, &to).await?;
                on_shown(&ctx2, generation, before.iid, |shown| shown.edit = None);
                Ok(())
            });
        }
        // The options of the merge, ticked in the menu of its button.
        "merge_merge" | "merge_squash" | "merge_rebase" | "merge_remove" => {
            ctx.with(|s| {
                let Some(shown) = &s.shown else {
                    return;
                };
                let mut how = s.how(shown);
                match action.trim_start_matches("merge_") {
                    "remove" => how.remove_source = !how.remove_source,
                    method => how.method = method.to_string(),
                }
                if let Some(shown) = &mut s.shown {
                    shown.merge = Some(how);
                }
            });
            ctx.render();
        }

        // Comments
        "comment" => {
            // "Request changes" wakes when there is something written.
            let woke = ctx.with(|s| {
                let Some(shown) = &mut s.shown else {
                    return false;
                };
                let was = shown.comment.trim().is_empty();
                shown.comment = text;
                was != shown.comment.trim().is_empty()
            });
            if woke {
                ctx.render();
            }
        }
        "comment:send" => {
            let said = ctx.with(|s| {
                let shown = s.shown.as_ref()?;
                let written = shown.comment.clone();
                (!written.trim().is_empty()).then_some((shown.request.iid, written))
            });
            let Some((iid, written)) = said else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.comment_sent").to_string(),
                move |client| async move {
                    client.comment(iid, written.trim()).await?;
                    on_shown(&ctx2, generation, iid, |shown| {
                        // What was written since stays.
                        if shown.comment == written {
                            shown.comment.clear();
                        }
                    });
                    Ok(())
                },
            );
        }
        "reply" => ctx.with(|s| {
            if let Some((_, answer)) = s.shown.as_mut().and_then(|m| m.reply.as_mut()) {
                *answer = text;
            }
        }),
        "reply:send" => {
            let said = ctx.with(|s| {
                let shown = s.shown.as_ref()?;
                let reply = shown.reply.clone()?;
                (!reply.1.trim().is_empty()).then_some((shown.request.iid, reply))
            });
            let Some((iid, reply)) = said else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.comment_sent").to_string(),
                move |client| async move {
                    client.reply(iid, &reply.0, reply.1.trim()).await?;
                    on_shown(&ctx2, generation, iid, |shown| {
                        if shown.reply.as_ref() == Some(&reply) {
                            shown.reply = None;
                        }
                    });
                    Ok(())
                },
            );
        }

        // Pipelines and jobs
        "run:new" | "run:cancel" => {
            ctx.with(|s| s.run_form = action == "run:new");
            reload(ctx);
        }
        "run_ref" => ctx.with(|s| s.run_ref = text),
        "workflow" => {
            ctx.with(|s| {
                let found = s.workflows.iter().flatten().find(|w| w.name == text);
                s.workflow = found.map(|w| w.id);
                s.run_values.clear();
            });
            ctx.render();
        }
        "pipeline:run" => {
            let asked = ctx.with(|s| {
                let workflow = s.chosen()?.clone();
                let given = |name: &str, usual: &str| {
                    let typed = s.run_values.get(name).map(String::as_str);
                    typed.unwrap_or(usual).to_string()
                };
                let values: Vec<(String, String)> = workflow
                    .inputs
                    .iter()
                    .map(|i| (i.name.clone(), given(&i.name, &i.value)))
                    .collect();
                let missing = workflow
                    .inputs
                    .iter()
                    .zip(&values)
                    .find(|(i, (_, value))| i.required && value.trim().is_empty())
                    .map(|(i, _)| i.name.clone());
                Some((workflow.id, s.run_ref.trim().to_string(), values, missing))
            });
            let Some((workflow, reference, values, missing)) = asked else {
                return;
            };
            let wrong = match missing {
                Some(name) => Some(t!("gh.run_missing", name = name.as_str()).to_string()),
                None if reference.is_empty() => Some(t!("gh.run_needs").to_string()),
                None => None,
            };
            if let Some(wrong) = wrong {
                ctx.with(|s| s.notice = Some((wrong, true)));
                ctx.render();
                return;
            }
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.pipeline_started").to_string(),
                move |client| async move {
                    client.run_workflow(workflow, &reference, &values).await?;
                    ctx2.answer(generation, |s| {
                        s.run_form = false;
                        s.run_values.clear();
                    });
                    Ok(())
                },
            );
        }
        "pipelines" => {
            if let Ok(id) = text.parse() {
                show_pipeline(ctx, id);
            }
        }
        "tags" => {
            ctx.with(|s| {
                s.tag = Some(text);
                s.tag_form = false;
                s.release_form = None;
            });
            ctx.render();
        }
        "tag:new" | "tag:cancel" => {
            ctx.with(|s| s.tag_form = action == "tag:new");
            ctx.render();
        }
        "release:new" => {
            ctx.with(|s| {
                let Some(tag) = s.tag.clone() else {
                    return;
                };
                let known = s.releases.iter().find(|r| r.tag_name == tag);
                s.release_form = Some(NewRelease {
                    name: known.map_or(tag.clone(), |r| r.name.clone()),
                    notes: known.map(|r| r.description.clone()).unwrap_or_default(),
                    prerelease: known.is_some_and(|r| r.prerelease),
                    known: known.map(|r| r.id),
                    tag,
                });
            });
            ctx.render();
        }
        "release:cancel" => {
            ctx.with(|s| s.release_form = None);
            ctx.render();
        }
        "release_name" | "release_notes" => ctx.with(|s| {
            if let Some(form) = &mut s.release_form {
                if action == "release_name" {
                    form.name = text;
                } else {
                    form.notes = text;
                }
            }
        }),
        "release_pre" => ctx.with(|s| {
            if let Some(form) = &mut s.release_form {
                form.prerelease = checked;
            }
        }),
        // The notes GitHub writes by itself, to be changed.
        "release:notes" => {
            let Some(tag) = ctx.with(|s| s.release_form.as_ref().map(|f| f.tag.clone())) else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(ctx, t!("gh.done").to_string(), move |client| async move {
                let notes = client.release_notes(&tag).await?;
                ctx2.answer(generation, |s| {
                    if let Some(form) = s.release_form.as_mut().filter(|f| f.tag == tag) {
                        if !form.notes.trim().is_empty() {
                            form.notes.push_str("\n\n");
                        }
                        form.notes.push_str(&notes);
                    }
                });
                Ok(())
            });
        }
        "release:save" => {
            let Some(form) = ctx.with(|s| s.release_form.clone()) else {
                return;
            };
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.release_saved").to_string(),
                move |client| async move {
                    client.release(&form).await?;
                    ctx2.answer(generation, |s| s.release_form = None);
                    Ok(())
                },
            );
        }
        "tag_name" => ctx.with(|s| s.tag_name = text),
        "tag_ref" => ctx.with(|s| s.tag_ref = text),
        "tag_message" => ctx.with(|s| s.tag_message = text),
        "tag:create" => {
            let (name, reference, message) = ctx.with(|s| {
                let reference = if s.tag_ref.trim().is_empty() {
                    s.default_branch.clone()
                } else {
                    s.tag_ref.clone()
                };
                (s.tag_name.clone(), reference, s.tag_message.clone())
            });
            if name.trim().is_empty() || reference.trim().is_empty() {
                ctx.with(|s| s.notice = Some((t!("gh.tag_needs").to_string(), true)));
                ctx.render();
                return;
            }
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.tag_created").to_string(),
                move |client| async move {
                    client.create_tag(&name, &reference, &message).await?;
                    ctx2.answer(generation, |s| {
                        s.tag = Some(name.trim().to_string());
                        s.tag_form = false;
                        s.tag_name.clear();
                        s.tag_ref.clear();
                        s.tag_message.clear();
                    });
                    Ok(())
                },
            );
        }
        other => with_argument(ctx, other),
    }
}

/// The web page of the project on show.
fn project_page(ctx: &Ctx) -> Option<String> {
    let project = ctx.with(|s| s.checkout.as_ref().map(|c| c.project.clone()))?;
    let address = lock(&ctx.store).address_of(&project);
    Some(format!("{address}/{}", project.path))
}

/// Shows a run.
fn show_pipeline(ctx: &Ctx, id: u64) {
    ctx.with(|s| {
        s.tab = Tab::Pipelines;
        s.run_form = false;
        s.pipeline = Some(Run {
            id,
            ..Run::default()
        });
    });
    reload(ctx);
}

/// What the forms of a pull request share (`new_…` to make one, `edit_…` to
/// change it): its words, its target, who reads it and its labels.
fn form_event(ctx: &Ctx, action: &str, text: &str) -> bool {
    let (new, field) = match (action.strip_prefix("new_"), action.strip_prefix("edit_")) {
        (Some(field), _) => (true, field),
        (_, Some(field)) => (false, field),
        _ => return false,
    };
    let (field, name) = field.split_once(':').unwrap_or((field, ""));
    let known = ctx.with(|s| {
        let person = s.people.iter().flatten().find(|u| u.username == text);
        let person = person.cloned();
        let edit = s.shown.as_mut().and_then(|m| m.edit.as_mut());
        let fields = match (&mut s.new, edit) {
            (Some(n), _) if new => (
                &mut n.title,
                &mut n.description,
                &mut n.target,
                &mut n.reviewers,
                &mut n.labels,
            ),
            (_, Some(e)) if !new => (
                &mut e.title,
                &mut e.description,
                &mut e.target,
                &mut e.reviewers,
                &mut e.labels,
            ),
            _ => return false,
        };
        let (title, description, target, reviewers, labels) = fields;
        match field {
            "title" => *title = text.to_string(),
            "description" => *description = text.to_string(),
            "target" => *target = text.to_string(),
            "reviewer" => reviewers.extend(person),
            "unreviewer" => reviewers.retain(|u| u.username != name),
            "label" => labels.push(text.to_string()),
            "unlabel" => labels.retain(|l| l != name),
            _ => return false,
        }
        true
    });
    // The description is not drawn again at each key typed.
    if known && field != "description" {
        ctx.render();
    }
    known
}

/// The actions that carry what they are about: `verb:argument`.
fn with_argument(ctx: &Ctx, action: &str) {
    if let Some(thread) = action.strip_prefix("reply:open:") {
        ctx.with(|s| {
            if let Some(shown) = &mut s.shown {
                shown.reply = Some((thread.to_string(), String::new()));
            }
        });
        ctx.render();
        return;
    }
    // A thread of the discussion, in the diff.
    if let Some(thread) = action.strip_prefix("spot:thread:") {
        ctx.with(|s| {
            let Some(shown) = &mut s.shown else {
                return;
            };
            let found = shown.discussions.iter().flatten().find(|d| d.id == thread);
            let position = found.and_then(|d| d.notes.first()?.position.clone());
            let place = found.and_then(|d| shown.place(d));
            if let (Some((file, _)), Some(position)) = (place, position) {
                shown.file = file;
                shown.part = Part::Files;
                if let Some(file) = shown.picked() {
                    let line = Line {
                        old_path: file.old_path.clone(),
                        new_path: file.new_path.clone(),
                        old: position.old_line,
                        new: position.new_line,
                    };
                    let text = shown.spot.take().map(|s| s.text).unwrap_or_default();
                    shown.spot = Some(Spot { line, text });
                }
            }
        });
        show_file(ctx);
        return;
    }
    for (verb, resolved) in [("resolve:", true), ("unresolve:", false)] {
        if let Some(thread) = action.strip_prefix(verb) {
            let thread = thread.to_string();
            act(ctx, t!("gh.done").to_string(), move |client| async move {
                client.resolve(&thread, resolved).await
            });
            return;
        }
    }
    let mut parts = action.split(':');
    let (Some(what), Some(verb), Some(Ok(id))) = (
        parts.next(),
        parts.next(),
        parts.next().map(str::parse::<u64>),
    ) else {
        return;
    };
    match (what, verb) {
        ("pipeline", "show") => show_pipeline(ctx, id),
        ("pipeline", "retry" | "rerun" | "cancel") => {
            let verb = verb.to_string();
            act(ctx, t!("gh.done").to_string(), move |client| async move {
                client.pipeline_action(id, &verb).await
            });
        }
        ("job", "log") => show_log(ctx, id),
        ("job", "retry") => {
            act(ctx, t!("gh.done").to_string(), move |client| async move {
                client.rerun_job(id).await
            });
        }
        _ => {}
    }
}

/// What is done once the user said yes.
fn confirmed(ctx: &Ctx, action: &str, before: Option<Seen>) {
    if let Some(name) = action.strip_prefix("tag:delete:") {
        let name = name.to_string();
        return act(
            ctx,
            t!("gh.tag_deleted").to_string(),
            move |client| async move { client.delete_tag(&name).await },
        );
    }
    if let Some(name) = action.strip_prefix("release:delete:") {
        let known = ctx.with(|s| {
            let found = s.releases.iter().find(|r| r.tag_name == name);
            found.map(|r| r.id)
        });
        let Some(id) = known else {
            return;
        };
        return act(
            ctx,
            t!("gh.release_deleted").to_string(),
            move |client| async move { client.delete_release(id).await },
        );
    }
    if let Some(id) = action.strip_prefix("pipeline:delete:") {
        let Ok(id) = id.parse() else {
            return;
        };
        let (ctx2, generation) = (ctx.clone(), ctx.now());
        return act(ctx, t!("gh.done").to_string(), move |client| async move {
            client.delete_pipeline(id).await?;
            ctx2.answer(generation, |s| s.pipeline = None);
            Ok(())
        });
    }
    let Some(Seen { request, how, .. }) = before else {
        return;
    };
    let iid = request.iid;
    match action {
        "mr:merge" => {
            act(ctx, t!("gh.merged").to_string(), move |client| async move {
                let sha = request.sha.clone().unwrap_or_default();
                // The branch of a fork is not ours to delete.
                let branch = request
                    .same_repository
                    .then_some(request.source_branch.as_str());
                client.merge(iid, &sha, &how, branch).await
            });
        }
        "mr:update" => {
            let (ctx2, generation) = (ctx.clone(), ctx.now());
            act(
                ctx,
                t!("gh.update_started").to_string(),
                move |client| async move {
                    let sha = request.sha.unwrap_or_default();
                    client.update_branch(iid, &sha).await?;
                    // Done in the background: looked at until it moved.
                    on_shown(&ctx2, generation, iid, |shown| shown.updating = Some(sha));
                    Ok(())
                },
            );
        }
        "mr:close" => act(ctx, t!("gh.done").to_string(), move |client| async move {
            client.set_open(iid, false).await
        }),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_log_is_as_a_terminal_would_leave_it() {
        assert_eq!(
            plain("\u{1b}[32;1m$ cargo test\u{1b}[0;m\r\n\u{1b}[0Kok\n\n  done\n"),
            "$ cargo test\nok\n\n  done\n"
        );
        assert_eq!(plain(" 10%\r 50%\r100%\nend"), "100%\nend\n");
    }
}
