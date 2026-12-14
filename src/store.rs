//! What the plugin keeps: for each server, the address of its web interface
//! and the token. A token is kept for the server it was typed for and given
//! to no other: a repository only says which server it is on.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::remote::Project;

#[cfg(not(test))]
const SERVICE: &str = "ardoise-github";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    /// The address of the web interface, when it is not `https://<host>`.
    pub address: String,
    /// The token, only when the system has no keychain.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token: String,
    /// A certificate authority (a PEM file) the server's certificate is
    /// checked against, for a server of a company.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ca: String,
    /// A proxy the requests to this server go through.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub proxy: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    /// By the host of the remotes.
    pub servers: BTreeMap<String, Server>,
    /// The project picked for a repository that has several (a fork and the
    /// one it is of), by its folder.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub picked: BTreeMap<String, Project>,
}

fn file() -> Option<PathBuf> {
    Some(crate::fsutil::data_dir()?.join("servers.json"))
}

#[cfg(not(test))]
fn keychain(host: &str) -> Option<keyring_core::Entry> {
    new_entry(SERVICE, host).ok()
}

impl Store {
    pub fn load() -> Store {
        file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = file().ok_or_else(|| t!("gh.err_store").to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        // Only its owner reads it: it may hold a token.
        crate::fsutil::write_atomic(&path, json.as_bytes(), true).map_err(|e| e.to_string())
    }

    /// The name a project's server is kept under: the alias of ssh when it
    /// has a token of its own, else the host.
    pub fn key(&self, project: &Project) -> String {
        if !project.alias.is_empty() && self.servers.contains_key(&project.alias) {
            project.alias.clone()
        } else {
            project.host.clone()
        }
    }

    /// The address of the web interface of a project's server.
    pub fn address_of(&self, project: &Project) -> String {
        self.custom_address(&self.key(project))
            .unwrap_or_else(|| format!("https://{}", project.host))
    }

    /// The address typed for a server, if one was.
    pub fn custom_address(&self, host: &str) -> Option<String> {
        self.servers
            .get(host)
            .map(|s| s.address.trim().to_string())
            .filter(|a| !a.is_empty())
    }

    /// Forgets every server, in the keychain too.
    pub fn forget_all(&mut self) {
        let hosts: Vec<String> = self.servers.keys().cloned().collect();
        for host in hosts {
            self.forget(&host);
        }
    }

    pub fn address(&self, host: &str) -> String {
        self.custom_address(host)
            .unwrap_or_else(|| format!("https://{host}"))
    }

    /// The certificate authority and the proxy of a server (empty: none).
    pub fn network(&self, host: &str) -> (String, String) {
        self.servers
            .get(host)
            .map(|s| (s.ca.trim().to_string(), s.proxy.trim().to_string()))
            .unwrap_or_default()
    }

    /// The token of a server (empty: none). The keychain may take a while:
    /// not on the thread that talks to the editor.
    pub fn token(&self, host: &str) -> String {
        let Some(server) = self.servers.get(host) else {
            return String::new();
        };
        if !server.token.is_empty() {
            return server.token.clone();
        }
        #[cfg(not(test))]
        if let Some(Ok(token)) = keychain(host).map(|e| e.get_password()) {
            return token;
        }
        String::new()
    }

    /// Keeps a token, in the keychain of the system when there is one; says
    /// whether it went there.
    pub fn set_token(&mut self, host: &str, token: &str) -> bool {
        let server = self.servers.entry(host.to_string()).or_default();
        #[cfg(not(test))]
        if keychain(host).is_some_and(|e| e.set_password(token).is_ok()) {
            server.token.clear();
            return true;
        }
        server.token = token.to_string();
        false
    }

    pub fn forget(&mut self, host: &str) {
        #[cfg(not(test))]
        if let Some(entry) = keychain(host) {
            let _ = entry.delete_credential();
        }
        self.servers.remove(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_given_to_the_server_it_was_typed_for_only() {
        let mut store = Store::default();
        store.set_token("gitlab.com", "secret");
        assert_eq!(store.token("gitlab.com"), "secret");
        assert_eq!(store.token("evil.example.com"), "");
        assert_eq!(store.address("gitlab.com"), "https://gitlab.com");
        store.servers.get_mut("gitlab.com").unwrap().address = "https://x.y/gitlab".into();
        assert_eq!(store.address("gitlab.com"), "https://x.y/gitlab");
        // An alias of ssh has the token of its server, or its own.
        let work = Project {
            host: "gitlab.com".into(),
            path: "a/b".into(),
            alias: "gitlab-work".into(),
        };
        assert_eq!(store.key(&work), "gitlab.com");
        store.set_token("gitlab-work", "other");
        assert_eq!(store.token(&store.key(&work)), "other");
        assert_eq!(store.address_of(&work), "https://gitlab.com");
        store.picked.insert("/code/app".into(), work);
        store.save().unwrap();
        assert_eq!(Store::load(), store);
        store.forget("gitlab.com");
        assert_eq!(store.token("gitlab.com"), "");
        store.forget_all();
        assert!(store.servers.is_empty() && store.token("gitlab-work").is_empty());
    }
}

/// An entry of the secret store of the system, which is reached on first use (and again
/// after a failure: a session service may start late).
#[cfg(all(not(test), any(target_os = "macos", target_os = "linux")))]
fn new_entry(service: &str, user: &str) -> keyring_core::Result<keyring_core::Entry> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READY: AtomicBool = AtomicBool::new(false);
    if !READY.load(Ordering::Acquire) {
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new()?;
        #[cfg(target_os = "linux")]
        let store = dbus_secret_service_keyring_store::Store::new()?;
        keyring_core::set_default_store(store);
        READY.store(true, Ordering::Release);
    }
    keyring_core::Entry::new(service, user)
}
