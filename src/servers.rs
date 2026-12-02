//! The servers of the settings page: the ones the plugin knows a token of,
//! forgetting one, adding one. What is done waits for Apply (with an editor
//! that keeps the changes waiting) in a draft; the keychain is touched on
//! Apply only.

use std::collections::{BTreeMap, BTreeSet};

use ardoise_plugin::protocol::UiEvent;
use ardoise_plugin::ui::*;

use crate::state::Link;
use crate::{lock, Ctx, SETTINGS};

/// What was done on the page and is not kept yet.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The servers to forget.
    pub forget: BTreeSet<String>,
    /// The servers to add (or to give a new token): host → (address, token).
    pub add: BTreeMap<String, (String, String, String, String)>,
    /// What is typed in the form.
    pub host: String,
    pub address: String,
    pub token: String,
    pub ca: String,
    pub proxy: String,
}

impl Draft {
    /// How many changes wait.
    pub fn pending(&self) -> usize {
        self.forget.len() + self.add.len()
    }

    /// The server typed in the form goes to the list of those to add.
    fn add_typed(&mut self) -> bool {
        let host = self
            .host
            .trim()
            .trim_start_matches("https://")
            .to_lowercase();
        let host = host.trim_end_matches('/').to_string();
        let token = self.token.trim().to_string();
        if host.is_empty() || token.is_empty() {
            return false;
        }
        let address = self.address.trim().trim_end_matches('/').to_string();
        let (ca, proxy) = (self.ca.trim().to_string(), self.proxy.trim().to_string());
        self.forget.remove(&host);
        self.add.insert(host, (address, token, ca, proxy));
        self.ca.clear();
        self.proxy.clear();
        self.host.clear();
        self.address.clear();
        self.token.clear();
        true
    }
}

/// The page: the servers known, what waits, and a form to add one.
pub fn view(draft: &Draft, known: &[(String, String)]) -> Node {
    let mut parts = vec![row([
        text(t!("gh.servers").to_string()).style(TextStyle::Bold),
        help(
            t!("gh.servers").to_string(),
            t!("gh.settings_help").to_string(),
        ),
    ])
    .spacing(8.0)];
    if known.is_empty() && draft.add.is_empty() {
        parts.push(text(t!("gh.settings_none").to_string()).style(TextStyle::Muted));
    }
    let mut lines: Vec<Node> = Vec::new();
    for (host, address) in known {
        let forgotten = draft.forget.contains(host);
        let mut line = vec![
            text(host.clone()).style(TextStyle::Bold),
            text(address.clone()).style(TextStyle::Muted),
            Node::Fill,
        ];
        if forgotten {
            line.push(badge(t!("gh.to_forget").to_string(), Tone::Warn));
            line.push(button(
                t!("gh.undo").to_string(),
                format!("srv:keep:{host}"),
            ));
        } else {
            line.push(
                button(
                    t!("gh.forget_server").to_string(),
                    format!("srv:forget:{host}"),
                )
                .icon("trash-2")
                .with_label()
                .button_style(ButtonStyle::Danger),
            );
        }
        lines.push(row(line).spacing(10.0));
    }
    for (host, (address, ..)) in &draft.add {
        let shown = if address.is_empty() {
            format!("https://{host}")
        } else {
            address.clone()
        };
        lines.push(
            row([
                text(host.clone()).style(TextStyle::Bold),
                text(shown).style(TextStyle::Muted),
                Node::Fill,
                badge(t!("gh.to_add").to_string(), Tone::Accent),
                button(t!("gh.undo").to_string(), format!("srv:unadd:{host}")),
            ])
            .spacing(10.0),
        );
    }
    if !lines.is_empty() {
        parts.push(card(lines).spacing(10.0));
    }
    parts.push(
        card([
            row([
                text(t!("gh.add_server").to_string()).style(TextStyle::Caption),
                help(
                    t!("gh.add_server").to_string(),
                    t!("gh.add_server_help").to_string(),
                ),
            ])
            .spacing(8.0),
            input("srv_host", draft.host.clone(), "github.com"),
            input(
                "srv_address",
                draft.address.clone(),
                t!("gh.address_hint").to_string(),
            ),
            row([
                text(t!("gh.network").to_string()).style(TextStyle::Caption),
                help(
                    t!("gh.network").to_string(),
                    t!("gh.network_help").to_string(),
                ),
            ])
            .spacing(8.0),
            input("srv_ca", draft.ca.clone(), t!("gh.ca_hint").to_string()),
            input(
                "srv_proxy",
                draft.proxy.clone(),
                t!("gh.proxy_hint").to_string(),
            ),
            Node::Input {
                id: "srv_token".into(),
                value: draft.token.clone(),
                placeholder: t!("gh.token").to_string(),
                submit: None,
                secret: true,
                width: None,
                focus: false,
                submit_back: None,
                cancel: None,
                browse: None,
            },
            row([
                Node::Fill,
                button(t!("gh.add").to_string(), "srv:add")
                    .icon("plus")
                    .with_label()
                    .button_style(ButtonStyle::Accent),
            ]),
        ])
        .spacing(8.0),
    );
    column(parts).spacing(12.0)
}

/// What was done on the settings page. `waits`: the editor keeps the changes
/// waiting.
pub fn event(ctx: &Ctx, event: &UiEvent) {
    let text = event.text().unwrap_or_default().to_string();
    let action = event.action.as_str();
    let changed = ctx.with(|s| {
        let d = &mut s.servers;
        match action {
            "srv_host" => d.host = text,
            "srv_address" => d.address = text,
            "srv_token" => d.token = text,
            "srv_ca" => d.ca = text,
            "srv_proxy" => d.proxy = text,
            "srv:add" => {
                if !d.add_typed() {
                    return false;
                }
            }
            _ => {
                if let Some(host) = action.strip_prefix("srv:forget:") {
                    d.add.remove(host);
                    d.forget.insert(host.to_string());
                } else if let Some(host) = action.strip_prefix("srv:keep:") {
                    d.forget.remove(host);
                } else if let Some(host) = action.strip_prefix("srv:unadd:") {
                    d.add.remove(host);
                } else {
                    return false;
                }
            }
        }
        true
    });
    if !changed {
        return;
    }
    let typing = matches!(
        action,
        "srv_host" | "srv_address" | "srv_token" | "srv_ca" | "srv_proxy"
    );
    if ctx.with(|s| s.settings_waits) {
        ctx.host
            .settings_pending(SETTINGS, ctx.with(|s| s.servers.pending()));
        // A field is not drawn again at each key typed.
        if !typing {
            ctx.render_settings();
        }
    } else if typing {
        // Nothing to keep yet.
    } else {
        apply(ctx);
    }
}

/// The draft is kept: the tokens go to the keychain, the forgotten ones
/// leave it. The project on show is connected again if its server changed.
pub fn apply(ctx: &Ctx) {
    let draft = ctx.with(|s| std::mem::take(&mut s.servers));
    if draft.pending() == 0 {
        ctx.with(|s| s.servers = draft);
        return;
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let store = ctx.store.clone();
        let (forget, add) = (draft.forget.clone(), draft.add.clone());
        let kept = tokio::task::spawn_blocking(move || {
            let mut store = lock(&store);
            for host in &forget {
                store.forget(host);
            }
            for (host, (address, token, ca, proxy)) in &add {
                store.set_token(host, token);
                if let Some(server) = store.servers.get_mut(host) {
                    server.address = address.clone();
                    server.ca = ca.clone();
                    server.proxy = proxy.clone();
                }
            }
            store.save()
        })
        .await;
        ctx.with(|s| {
            // What was typed in the form stays.
            s.servers.host = draft.host.clone();
            s.servers.address = draft.address.clone();
            s.servers.token = draft.token.clone();
            let current = s.host().map(str::to_string);
            let touched = |h: &String| current.as_ref() == Some(h);
            if draft.forget.iter().any(touched) {
                s.link = Link::NoToken;
                s.requests = None;
                s.shown = None;
                s.pipelines = None;
                s.tags = None;
            } else if draft.add.keys().any(touched) {
                s.link = Link::Checking;
            }
            if let Ok(Err(error)) = &kept {
                s.notice = Some((error.clone(), true));
            }
        });
        ctx.host.settings_pending(SETTINGS, 0);
        ctx.render_settings();
        ctx.render();
        ctx.connect().await;
    });
}

/// Cancel: what waits is given up.
pub fn cancel(ctx: &Ctx) {
    ctx.with(|s| s.servers = Draft::default());
    ctx.host.settings_pending(SETTINGS, 0);
    ctx.render_settings();
}

/// Reset: every server known waits to be forgotten.
pub fn reset(ctx: &Ctx) {
    let known: Vec<String> = lock(&ctx.store).servers.keys().cloned().collect();
    let pending = ctx.with(|s| {
        s.servers.add.clear();
        s.servers.forget = known.into_iter().collect();
        s.servers.pending()
    });
    ctx.host.settings_pending(SETTINGS, pending);
    ctx.render_settings();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(host: &str, token: &str) -> Draft {
        Draft {
            host: host.into(),
            token: token.into(),
            address: "https://git.example.com/".into(),
            ..Draft::default()
        }
    }

    #[test]
    fn a_server_typed_waits_to_be_added_and_the_form_empties() {
        let mut draft = typed(" https://Git.Example.com/ ", " tok ");
        assert!(draft.add_typed());
        assert_eq!(
            draft.add["git.example.com"],
            (
                "https://git.example.com".to_string(),
                "tok".to_string(),
                String::new(),
                String::new()
            )
        );
        assert_eq!(draft.pending(), 1);
        assert!(draft.host.is_empty() && draft.token.is_empty());
        // Nothing to add without a host and a token.
        assert!(!typed("", "x").add_typed());
        assert!(!typed("a.b", "").add_typed());
    }

    #[test]
    fn adding_a_server_that_was_to_be_forgotten_keeps_it() {
        let mut draft = typed("git.example.com", "tok");
        draft.forget.insert("git.example.com".into());
        draft.add_typed();
        assert!(draft.forget.is_empty());
    }

    #[test]
    fn the_page_shows_what_waits_and_has_a_form_with_a_secret_token() {
        let mut draft = Draft::default();
        draft.forget.insert("old.example.com".into());
        draft.add.insert(
            "new.example.com".into(),
            (String::new(), "t".into(), String::new(), String::new()),
        );
        let known = vec![(
            "old.example.com".to_string(),
            "https://old.example.com".to_string(),
        )];
        let page = serde_json::to_string(&view(&draft, &known)).unwrap();
        assert!(page.contains("srv:keep:old.example.com"));
        assert!(page.contains("srv:unadd:new.example.com"));
        assert!(page.contains("\"secret\":true"));
        let page = serde_json::to_string(&view(&typed("a.b", "t"), &known)).unwrap();
        assert!(page.contains("srv:forget:old.example.com") && page.contains("srv:add"));
    }
}
