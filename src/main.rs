//! The GitHub plugin of Ardoise: the pull requests of the repository (list,
//! make, read with their files, diffs and comments, review, merge, close),
//! the runs of GitHub Actions and their jobs, the tags. It shows as a tab of
//! the Git panel and works with or without the Git plugin.

#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

mod actions;
mod api;
mod diff;
mod fsutil;
mod remote;
mod servers;
mod state;
mod store;
mod ui;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ardoise_plugin::protocol::{Context, InitializeParams, Settings, UiEvent};
use ardoise_plugin::{run, Host, Plugin};

use api::{Client, Error};
use state::{Link, State, Tab, FILTERS};
use store::Store;

pub const PANEL: &str = "main";
pub const SETTINGS: &str = "settings";

/// How often what the server is working out is looked at while the panel is
/// open; a pipeline that runs, or a server that did not answer, every
/// `SLOW` times.
const TICK: Duration = Duration::from_secs(3);
const SLOW: u32 = 5;
/// How many times in a row a merge is waited for, not to ask for ever.
const PATIENCE: u32 = 40;

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// The state, and how to talk to the editor, for the work done in the
/// background.
#[derive(Clone)]
pub struct Ctx {
    pub shared: Arc<Mutex<State>>,
    pub store: Arc<Mutex<Store>>,
    pub host: Host,
    pub open: Arc<AtomicBool>,
    /// Changes with the project: an answer asked for another one is dropped.
    pub generation: Arc<AtomicU64>,
    /// Changes when something was done on the server: what was being read
    /// before is too old.
    pub epoch: Arc<AtomicU64>,
}

/// What an answer is checked against before it is kept.
#[derive(Clone, Copy)]
pub struct Ticket {
    generation: u64,
    epoch: u64,
}

impl Ctx {
    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut lock(&self.shared))
    }

    pub fn now(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Changes the state, if the project is still the one of `generation`.
    pub fn answer(&self, generation: u64, f: impl FnOnce(&mut State)) {
        let mut state = lock(&self.shared);
        if self.now() == generation {
            f(&mut state);
        }
    }

    pub fn ticket(&self) -> Ticket {
        Ticket {
            generation: self.now(),
            epoch: self.epoch.load(Ordering::SeqCst),
        }
    }

    /// Keeps what was read, unless the project is another one or something
    /// was done on the server since. Says whether it was kept.
    pub fn read(&self, ticket: Ticket, f: impl FnOnce(&mut State)) -> bool {
        let fresh = self.epoch.load(Ordering::SeqCst) == ticket.epoch;
        if fresh {
            self.answer(ticket.generation, f);
        }
        fresh
    }

    pub fn render(&self) {
        let state = lock(&self.shared);
        self.host.render(PANEL, ui::panel(&state));
    }

    pub fn render_settings(&self) {
        let hosts: Vec<(String, String)> = {
            let store = lock(&self.store);
            store
                .servers
                .keys()
                .map(|h| (h.clone(), store.address(h)))
                .collect()
        };
        let state = lock(&self.shared);
        self.host
            .render(SETTINGS, servers::view(&state.servers, &hosts));
    }

    /// The client of the project on show, when its server has a token.
    pub async fn client(&self) -> Option<Result<Client, Error>> {
        let project = self.with(|s| s.checkout.as_ref().map(|c| c.project.clone()))?;
        self.client_of(project).await
    }

    pub async fn client_of(&self, project: remote::Project) -> Option<Result<Client, Error>> {
        // A token is never sent to a server of another forge.
        if remote::elsewhere(&project.host) {
            return None;
        }
        let store = self.store.clone();
        let of = project.clone();
        // The keychain may take a while: away from the other tasks.
        let (address, token, (ca, proxy)) = tokio::task::spawn_blocking(move || {
            let store = lock(&store);
            let key = store.key(&of);
            (
                store.address_of(&of),
                store.token(&key),
                store.network(&key),
            )
        })
        .await
        .ok()?;
        (!token.is_empty())
            .then(|| Client::with_network(&address, &project.path, &token, &ca, &proxy))
    }

    /// Tries the token of the server, then reads what is on show.
    pub async fn connect(&self) {
        let generation = self.now();
        let project = self.with(|s| s.checkout.as_ref().map(|c| c.project.clone()));
        let elsewhere = project.as_ref().is_some_and(|p| remote::elsewhere(&p.host));
        let link = match self.client().await {
            None if elsewhere => Link::Elsewhere,
            None => Link::NoToken,
            Some(Err(error)) => Link::Failed(error.to_string()),
            Some(Ok(client)) => match client.me().await {
                Ok(user) => Link::Ready(user),
                Err(error) if error.passes() => Link::Unreachable(error.to_string()),
                Err(error) => Link::Failed(error.to_string()),
            },
        };
        let ready = matches!(link, Link::Ready(_));
        // The address typed before is there to be kept or changed.
        let address = project.and_then(|p| {
            let store = lock(&self.store);
            store.custom_address(&store.key(&p))
        });
        self.answer(generation, |s| {
            if !ready && s.address.is_empty() {
                s.address = address.unwrap_or_default();
            }
            s.link = link;
        });
        self.render();
        if ready {
            self.load().await;
        }
    }

    /// Reads again what the tab shows.
    pub async fn load(&self) {
        let ticket = self.ticket();
        let Some(Ok(client)) = self.client().await else {
            return;
        };
        let result = actions::read(self, &client, ticket).await;
        if let Err(error) = result {
            self.read(ticket, |s| match error {
                Error::Unauthorized => s.link = Link::Failed(error.to_string()),
                other => s.notice = Some((other.to_string(), true)),
            });
        }
        self.render();
    }

    /// Looks whether what the server was working out is known.
    async fn look_again(&self) {
        let ticket = self.ticket();
        let shown = self.with(|s| s.shown.as_ref().map(|m| m.request.iid));
        let (Some(iid), Some(Ok(client))) = (shown, self.client().await) else {
            return;
        };
        let Ok(request) = client.merge_request(iid).await else {
            return;
        };
        let mut moved = false;
        self.read(ticket, |s| {
            if let Some(shown) = s.shown.as_mut().filter(|m| m.request.iid == iid) {
                moved = shown.request.sha != request.sha;
                shown.request = request;
            }
        });
        // Rebased: its files and its pipelines are others.
        if moved {
            self.load().await;
        } else {
            self.render();
        }
    }

    /// Reads what the projects open in the editor are, to pick one.
    async fn list_projects(&self) {
        let workspace = self.with(|s| s.workspace.clone());
        let found = tokio::task::spawn_blocking(move || {
            workspace
                .into_iter()
                .map(|folder| {
                    let checkout = remote::detect(&folder);
                    (folder, checkout)
                })
                .collect()
        })
        .await;
        if let Ok(found) = found {
            self.with(|s| s.projects = found);
            self.render();
        }
    }

    /// Looks for the project to show, the one of the file in front first
    /// (see [`remote::choose`]).
    pub async fn follow(&self) {
        let (file, workspace, current) = self.with(|s| {
            let current = s.checkout.as_ref().map(|c| c.root.clone());
            (s.file.clone(), s.workspace.clone(), current)
        });
        let asked = (file.clone(), workspace.clone());
        let found = tokio::task::spawn_blocking(move || {
            remote::choose(file.as_deref(), current.as_deref(), &workspace)
        })
        .await
        .ok()
        .flatten();
        let Some(mut found) = found else {
            return;
        };
        // Another project of this repository was picked (the one a fork is
        // of), on a server it has a remote on.
        let picked = lock(&self.store)
            .picked
            .get(&*found.root.to_string_lossy())
            .cloned();
        if let Some(picked) = picked {
            if found.remotes.iter().any(|r| r.project.host == picked.host) {
                found.project = picked;
            }
        }
        let changed = {
            let mut state = lock(&self.shared);
            // Another file or project since: it is looked for on its own.
            if (&state.file, &state.workspace) != (&asked.0, &asked.1) {
                return;
            }
            let same = state
                .checkout
                .as_ref()
                .is_some_and(|c| c.project == found.project);
            if !same {
                self.generation.fetch_add(1, Ordering::SeqCst);
                state.reset();
            }
            state.checkout = Some(found);
            !same
        };
        self.render();
        if changed && self.open.load(Ordering::SeqCst) {
            self.connect().await;
        }
    }
}

struct GitHub {
    host: Option<Host>,
    shared: Arc<Mutex<State>>,
    store: Arc<Mutex<Store>>,
    open: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    epoch: Arc<AtomicU64>,
    runtime: tokio::runtime::Runtime,
}

impl GitHub {
    fn ctx(&self) -> Option<Ctx> {
        Some(Ctx {
            shared: self.shared.clone(),
            store: self.store.clone(),
            host: self.host.clone()?,
            open: self.open.clone(),
            generation: self.generation.clone(),
            epoch: self.epoch.clone(),
        })
    }

    /// The panel is on show: connected if it is not, else read again.
    fn shown(&self) {
        let Some(ctx) = self.ctx() else {
            return;
        };
        self.runtime.spawn(async move {
            ctx.list_projects().await;
            ctx.follow().await;
            // Asked for by a command: the project is known now.
            ctx.with(|s| {
                if std::mem::take(&mut s.new_asked) {
                    if s.new.is_none() {
                        s.new = Some(s.draft());
                    }
                    s.new_open = true;
                }
            });
            match ctx.with(|s| s.link.clone()) {
                Link::Ready(_) => ctx.load().await,
                _ => ctx.connect().await,
            }
        });
    }
}

impl Plugin for GitHub {
    fn initialize(&mut self, host: &Host, params: &InitializeParams) {
        rust_i18n::set_locale(&params.settings.locale);
        fsutil::set_data_dir(params.data_dir.clone());
        self.host = Some(host.clone());
        *lock(&self.store) = Store::load();
        lock(&self.shared).workspace = params.workspace.clone();
        let Some(ctx) = self.ctx() else {
            return;
        };
        self.runtime.spawn(async move {
            let (mut turn, mut waited) = (0u32, 0);
            loop {
                tokio::time::sleep(TICK).await;
                turn = turn.wrapping_add(1);
                if !ctx.open.load(Ordering::SeqCst) || ctx.with(|s| s.busy) {
                    continue;
                }
                let (checking, running, lost) = ctx.with(|s| {
                    let lost = matches!(s.link, Link::Unreachable(_));
                    (s.checking(), s.pipeline_running(), lost)
                });
                waited = if checking { waited + 1 } else { 0 };
                let slow = turn.is_multiple_of(SLOW);
                if slow && lost {
                    ctx.connect().await;
                } else if slow && running {
                    ctx.load().await;
                } else if checking && waited <= PATIENCE {
                    ctx.look_again().await;
                }
            }
        });
    }

    fn command(&mut self, host: &Host, command: &str, context: &Context) {
        if !context.workspace.is_empty() {
            lock(&self.shared).workspace = context.workspace.clone();
        }
        let tab = match command {
            "github.actions" => Tab::Pipelines,
            "github.tags" => Tab::Tags,
            _ => Tab::MergeRequests,
        };
        {
            let mut state = lock(&self.shared);
            state.tab = tab;
            if context.file.is_some() {
                state.file = context.file.clone();
            }
            if command == "github.pr_new" {
                state.new_asked = true;
            }
        }
        host.show_panel(PANEL);
        self.open.store(true, Ordering::SeqCst);
        self.shown();
    }

    fn panel_opened(&mut self, _: &Host, panel: &str) {
        match panel {
            PANEL => {
                self.open.store(true, Ordering::SeqCst);
                if let Some(ctx) = self.ctx() {
                    ctx.render();
                }
                self.shown();
            }
            SETTINGS => {
                if let Some(ctx) = self.ctx() {
                    ctx.render_settings();
                }
            }
            _ => {}
        }
    }

    fn panel_closed(&mut self, _: &Host, panel: &str) {
        if panel == PANEL {
            self.open.store(false, Ordering::SeqCst);
        }
    }

    fn ui_event(&mut self, _: &Host, event: &UiEvent) {
        let Some(ctx) = self.ctx() else {
            return;
        };
        let _guard = self.runtime.enter();
        if event.panel == SETTINGS {
            servers::event(&ctx, event);
            return;
        }
        actions::event(&ctx, event);
    }

    fn settings_mode(&mut self, _: &Host, draft: bool) {
        let Some(ctx) = self.ctx() else {
            return;
        };
        ctx.with(|s| s.settings_waits = draft);
        if draft {
            ctx.host
                .settings_pending(SETTINGS, ctx.with(|s| s.servers.pending()));
        }
    }

    fn settings_apply(&mut self, _: &Host, panel: &str) {
        let Some(ctx) = self.ctx() else {
            return;
        };
        if panel == SETTINGS {
            let _guard = self.runtime.enter();
            servers::apply(&ctx);
        }
    }

    fn settings_cancel(&mut self, _: &Host, panel: &str) {
        if let (SETTINGS, Some(ctx)) = (panel, self.ctx()) {
            servers::cancel(&ctx);
        }
    }

    fn settings_reset(&mut self, _: &Host, panel: &str) {
        if let (SETTINGS, Some(ctx)) = (panel, self.ctx()) {
            servers::reset(&ctx);
        }
    }

    /// The plugin is removed with its data: the tokens leave the keychain.
    fn forget_data(&mut self, _: &Host) -> Result<(), String> {
        let mut store = lock(&self.store);
        store.forget_all();
        store.save()
    }

    fn active_file_changed(&mut self, _: &Host, path: Option<&Path>) {
        let Some(path) = path else {
            return;
        };
        lock(&self.shared).file = Some(path.to_path_buf());
        if let Some(ctx) = self.ctx() {
            self.runtime.spawn(async move { ctx.follow().await });
        }
    }

    fn workspace_changed(&mut self, _: &Host, folders: &[PathBuf]) {
        let Some(ctx) = self.ctx() else {
            return;
        };
        ctx.with(|s| {
            let before = std::mem::replace(&mut s.workspace, folders.to_vec());
            // A project closed is not followed any more.
            let within =
                |all: &[PathBuf], file: &Path| all.iter().any(|folder| file.starts_with(folder));
            s.file = s
                .file
                .take()
                .filter(|f| within(folders, f) || !within(&before, f));
        });
        self.runtime.spawn(async move {
            ctx.list_projects().await;
            ctx.follow().await;
        });
    }

    fn settings_changed(&mut self, _: &Host, settings: &Settings) {
        rust_i18n::set_locale(&settings.locale);
        if let Some(ctx) = self.ctx() {
            ctx.render();
        }
    }
}

fn main() -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // The filter of the list starts on the pull requests still open.
    debug_assert_eq!(FILTERS[0], "opened");
    run(GitHub {
        host: None,
        shared: Arc::default(),
        store: Arc::default(),
        open: Arc::default(),
        generation: Arc::default(),
        epoch: Arc::default(),
        runtime,
    })
}
