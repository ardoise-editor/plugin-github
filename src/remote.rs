//! Which project of which server a folder is, as its remotes say.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// A project on a server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    /// The server, with its port if the address gives one for the web
    /// (`gitlab.com`, `git.example.com:8443`).
    pub host: String,
    /// `group/sub/name`.
    pub path: String,
    /// The name the remote gives the server, when it is an alias of the ssh
    /// configuration (`github.com-work`): an account can have its own token.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub alias: String,
}

/// A remote of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub url: String,
    pub project: Project,
}

/// The server an ssh host is, as `ssh -G` says it of `said`: an alias
/// (`github-work`, `github.com-work`) stands for another name. A full name that only
/// connects elsewhere (a bastion, an address) stays what the web knows.
fn real_host(host: &str, said: &str) -> String {
    let name = said.trim().to_lowercase();
    // The doors some servers have for ssh over the port of https.
    let name = match name.as_str() {
        "ssh.github.com" => "github.com".to_string(),
        "altssh.gitlab.com" => "gitlab.com".to_string(),
        "altssh.bitbucket.org" => "bitbucket.org".to_string(),
        _ => name,
    };
    let full = name.contains('.') && name.parse::<std::net::IpAddr>().is_err();
    let alias = !host.contains('.')
        || host
            .strip_prefix(name.as_str())
            .is_some_and(|rest| rest.starts_with(['-', '_', '.']))
        || ["github.com", "gitlab.com", "bitbucket.org"].contains(&name.as_str());
    if full && alias {
        name
    } else {
        host.to_string()
    }
}

/// The server an ssh host is, by the ssh configuration of the user (asked
/// once).
fn resolve(host: &str) -> String {
    static KNOWN: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let known = KNOWN.get_or_init(Mutex::default);
    if let Some(found) = crate::lock(known).get(host) {
        return found.clone();
    }
    // A host, not an option of ssh. `-G` only reads the configuration.
    let said = (!host.starts_with('-'))
        .then(|| Command::new("ssh").args(["-G", host]).output().ok())
        .flatten()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(|line| line.strip_prefix("hostname ").map(str::to_string))
        });
    let found = said.map_or_else(|| host.to_string(), |said| real_host(host, &said));
    crate::lock(known).insert(host.to_string(), found.clone());
    found
}

/// The project of a remote, the aliases of ssh followed.
fn project_of(url: &str) -> Option<Project> {
    let mut project = parse(url)?;
    let web = url.trim().starts_with("http://") || url.trim().starts_with("https://");
    if !web {
        let real = resolve(&project.host);
        if real != project.host {
            project.alias = std::mem::replace(&mut project.host, real);
        }
    }
    Some(project)
}

/// Reads a remote address: `https://host/group/name.git`,
/// `ssh://git@host:22/group/name.git` or `git@host:group/name.git`.
pub fn parse(url: &str) -> Option<Project> {
    let url = url.trim();
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        let (authority, path) = rest.split_once('/')?;
        // A user or a token written in the address is not part of the host.
        let host = authority.rsplit('@').next()?;
        (host.to_string(), path)
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        // The port of ssh is not the one of the web.
        (host.split(':').next()?.to_string(), path)
    } else {
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') || !authority.contains('@') {
            return None;
        }
        (authority.rsplit('@').next()?.to_string(), path)
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let good = |part: &str| !part.is_empty() && part != "." && part != "..";
    if host.is_empty() || !path.contains('/') || !path.split('/').all(good) {
        return None;
    }
    Some(Project {
        host: host.to_lowercase(),
        path: path.to_string(),
        alias: String::new(),
    })
}

/// The servers known to be of another forge: no token is asked for them, and
/// none is sent to them.
const OTHERS: &[&str] = &[
    "gitlab",
    "bitbucket",
    "codeberg",
    "gitea",
    "forgejo",
    "dev.azure",
    "visualstudio",
    "sr.ht",
];

/// Whether a server is known not to be a GitHub.
pub fn elsewhere(host: &str) -> bool {
    !named(host) && OTHERS.iter().any(|other| host.contains(other))
}

/// Whether a server says by its name that it is a GitHub.
fn named(host: &str) -> bool {
    host.contains("github")
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = quiet(dir, args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// What a folder of the disk says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    /// The top folder of the repository.
    pub root: PathBuf,
    pub project: Project,
    /// The branch checked out, if one is.
    pub branch: Option<String>,
    /// Its remotes that may be on this forge.
    pub remotes: Vec<Remote>,
}

impl Checkout {
    /// Where a file of the project is on the disk, if it is there. The server
    /// gives the path: it is not followed out of the repository.
    pub fn file(&self, path: &str) -> Option<PathBuf> {
        let inside = Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        let file = self.root.join(path);
        (inside && file.is_file()).then_some(file)
    }

    /// The same, when what is on the disk is what the commit `sha` has.
    pub fn file_as_in(&self, path: &str, sha: &str) -> Option<PathBuf> {
        let file = self.file(path)?;
        // A commit, not an option of git.
        if sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Command::new("git")
            .args(["--literal-pathspecs", "diff", "--quiet", sha, "--", path])
            .current_dir(&self.root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
            .then_some(file)
    }
}

impl Checkout {
    /// What git fetches the project on show from: its remote, else its
    /// address, made as the one of another remote of the server.
    fn fetched_from(&self) -> Option<String> {
        if let Some(remote) = self.remotes.iter().find(|r| r.project == self.project) {
            return Some(remote.name.clone());
        }
        let like = self
            .remotes
            .iter()
            .find(|r| r.project.host == self.project.host)?;
        let at = like.url.rfind(&like.project.path)?;
        let end = at + like.project.path.len();
        Some(format!(
            "{}{}{}",
            &like.url[..at],
            self.project.path,
            &like.url[end..]
        ))
    }

    /// Checks out the branch of a pull request: its own when it is of this project,
    /// else (a fork) one named after its number. A branch already here moves
    /// forward only. Says its name.
    pub fn take(&self, number: u64, branch: Option<&str>) -> Result<String, String> {
        let from = self
            .fetched_from()
            .ok_or_else(|| t!("gh.take_no_remote").to_string())?;
        let remote = self.remotes.iter().any(|r| r.name == from);
        let run = |args: &[&str]| -> Result<String, String> {
            let out = quiet(&self.root, args)
                .output()
                .map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        };
        let (name, wanted) = match branch {
            Some(branch) => (branch.to_string(), format!("refs/heads/{branch}")),
            None => (format!("pr-{number}"), format!("refs/pull/{number}/head")),
        };
        // The server names it: a branch, not an option of git.
        run(&["check-ref-format", "--branch", &name])?;
        let mut fetch = quiet(&self.root, &["fetch", "--quiet", "--", &from, &wanted]);
        // ssh asks nothing either, unless the user has a command of their own.
        if std::env::var_os("GIT_SSH_COMMAND").is_none()
            && git(&self.root, &["config", "core.sshCommand"]).is_none()
        {
            fetch.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
        }
        let out = fetch.output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let sha = run(&["rev-parse", "FETCH_HEAD"])?;
        let here = format!("refs/heads/{name}");
        if run(&["show-ref", "--verify", "--quiet", &here]).is_ok() {
            run(&["switch", "--quiet", &name])?;
            run(&["merge", "--quiet", "--ff-only", &sha])?;
        } else {
            run(&["switch", "--quiet", "-c", &name, &sha])?;
            // Pushed and pulled where it is from. Not being able to say so
            // does not undo what was done.
            if remote && branch.is_some() {
                let tracked = format!("refs/remotes/{from}/{name}");
                let _ = run(&["update-ref", &tracked, &sha]);
                let _ = run(&["branch", "--quiet", "-u", &format!("{from}/{name}")]);
            }
        }
        Ok(name)
    }
}

/// `git`, asking nothing: there is no one to answer it.
fn quiet(dir: &Path, args: &[&str]) -> Command {
    let mut git = Command::new("git");
    git.args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    git
}

/// The project of the repository holding `path` (a file or a folder): among
/// its remotes (`origin` first), the one on a server named as a GitHub, else
/// on a server that may be one, else the first (another forge).
pub fn detect(path: &Path) -> Option<Checkout> {
    let dir = if path.is_dir() { path } else { path.parent()? };
    let names = git(dir, &["remote"])?;
    let mut names: Vec<&str> = names.lines().collect();
    names.sort_by_key(|name| *name != "origin");
    let mut remotes: Vec<Remote> = names
        .iter()
        .filter_map(|name| {
            let url = git(dir, &["remote", "get-url", name])?;
            Some(Remote {
                name: name.to_string(),
                project: project_of(&url)?,
                url,
            })
        })
        .collect();
    let project = remotes
        .iter()
        .find(|r| named(&r.project.host))
        .or_else(|| remotes.iter().find(|r| !elsewhere(&r.project.host)))
        .or_else(|| remotes.first())?
        .project
        .clone();
    remotes.retain(|r| !elsewhere(&r.project.host));
    Some(Checkout {
        root: PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"])?),
        project,
        remotes,
        branch: git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
    })
}

/// The project to show: the one of `file`, else the one on show (`current`,
/// its folder) while it is open, else the first one open. One that is on
/// another forge is taken only when there is no other.
pub fn choose(
    file: Option<&Path>,
    current: Option<&Path>,
    workspace: &[PathBuf],
) -> Option<Checkout> {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let current = current.filter(|root| {
        let root = real(root);
        workspace
            .iter()
            .map(|folder| real(folder))
            .any(|folder| folder.starts_with(&root) || root.starts_with(&folder))
    });
    let mut other = None;
    for path in file
        .into_iter()
        .chain(current)
        .chain(workspace.iter().map(PathBuf::as_path))
    {
        match detect(path) {
            Some(found) if !elsewhere(&found.project.host) => return Some(found),
            Some(found) => other = other.or(Some(found)),
            None => {}
        }
    }
    other
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(host: &str, path: &str) -> Option<Project> {
        Some(Project {
            host: host.into(),
            path: path.into(),
            alias: String::new(),
        })
    }

    #[test]
    fn every_way_of_writing_a_remote_is_read() {
        assert_eq!(
            parse("git@gitlab.com:group/sub/app.git"),
            project("gitlab.com", "group/sub/app")
        );
        assert_eq!(
            parse("https://oauth2:secret@Git.Example.com:8443/a/b.git/"),
            project("git.example.com:8443", "a/b")
        );
        assert_eq!(
            parse("ssh://git@git.example.com:2222/a/b"),
            project("git.example.com", "a/b")
        );
        for bad in [
            "",
            "/a/local/folder",
            "https://gitlab.com/only-a-name",
            "https://gitlab.com/a/../b",
            "C:\\code\\a",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_folder_says_its_project_and_its_branch() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-q", "-b", "topic"]);
        assert_eq!(detect(dir.path()), None, "no remote yet");
        run(&["remote", "add", "origin", "git@gitlab.com:me/app.git"]);
        let found = detect(dir.path()).unwrap();
        assert_eq!(found.project.path, "me/app");
        assert_eq!(found.branch.as_deref(), Some("topic"));
    }

    fn repository(remotes: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-q", "-b", "main"]);
        for (name, url) in remotes {
            run(&["remote", "add", name, url]);
        }
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "--no-verify", "-m", "first"]);
        dir
    }

    #[test]
    fn another_forge_is_known_and_the_remote_of_this_one_is_found_among_several() {
        for host in ["gitlab.com", "gitlab.example.com", "bitbucket.org"] {
            assert!(elsewhere(host), "{host}");
        }
        for host in ["github.com", "github.example.com", "git.example.com"] {
            assert!(!elsewhere(host), "{host}");
        }
        let found = |remotes: &[(&str, &str)]| {
            detect(repository(remotes).path())
                .unwrap()
                .project
                .host
                .clone()
        };
        let (here, other) = ("git@github.com:a/b.git", "https://gitlab.com/a/b.git");
        let unknown = "git@git.example.com:a/b.git";
        assert_eq!(found(&[("origin", other), ("mirror", here)]), "github.com");
        assert_eq!(
            found(&[("origin", other), ("z", unknown)]),
            "git.example.com"
        );
        assert_eq!(found(&[("origin", other)]), "gitlab.com");
    }

    #[test]
    fn the_project_shown_is_the_one_of_the_file_unless_it_is_on_another_forge() {
        let first = repository(&[("origin", "git@github.com:a/first.git")]);
        let second = repository(&[("origin", "git@github.com:a/second.git")]);
        let other = repository(&[("origin", "git@gitlab.com:a/other.git")]);
        let open = [&other, &first, &second].map(|dir| dir.path().to_path_buf());
        let shown = |file: Option<&Path>, current: Option<&Path>, open: &[PathBuf]| {
            choose(file, current, open).map(|found| found.project.path)
        };
        let file = |dir: &tempfile::TempDir| dir.path().join("a.txt");
        let is = |name: &str| Some(format!("a/{name}"));
        assert_eq!(shown(None, None, &open), is("first"));
        assert_eq!(shown(Some(&file(&second)), None, &open), is("second"));
        // A file of another forge leaves the project on show…
        let current = Some(second.path());
        assert_eq!(shown(Some(&file(&other)), current, &open), is("second"));
        // …unless it was closed.
        assert_eq!(shown(Some(&file(&other)), current, &open[..2]), is("first"));
        assert_eq!(shown(None, current, &open[..1]), is("other"));
        assert_eq!(shown(None, None, &[]), None);
    }

    #[test]
    fn an_alias_of_ssh_is_the_server_it_stands_for() {
        for (host, said, real) in [
            ("github-work", "github.com", "github.com"),
            ("github.com-work", "github.com", "github.com"),
            ("github.com", "ssh.github.com", "github.com"),
            ("gitlab.com", "altssh.gitlab.com", "gitlab.com"),
            ("work", "git.example.com", "git.example.com"),
            // A full name stays what the web knows, wherever ssh connects.
            ("git.example.com", "10.0.0.5", "git.example.com"),
            ("git.example.com", "bastion.example.com", "git.example.com"),
            // Nothing is known of it.
            ("work", "work", "work"),
        ] {
            assert_eq!(real_host(host, said), real, "{host}");
        }
    }

    #[test]
    fn the_branch_of_a_request_is_checked_out_and_moves_forward_only() {
        let server = repository(&[]);
        let run = |dir: &Path, args: &[&str]| {
            let out = quiet(dir, args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let commit = |text: &str| {
            std::fs::write(server.path().join("a.txt"), text).unwrap();
            run(server.path(), &["commit", "-qam", text, "--no-verify"]);
            run(server.path(), &["rev-parse", "HEAD"])
        };
        run(server.path(), &["switch", "-qc", "topic"]);
        let first = commit("two");
        run(server.path(), &["update-ref", "refs/pull/7/head", &first]);
        let mine = repository(&[("origin", "git@github.com:a/b.git")]);
        run(
            mine.path(),
            &[
                "remote",
                "set-url",
                "origin",
                server.path().to_str().unwrap(),
            ],
        );
        let project = Project {
            host: "github.com".into(),
            path: "a/b".into(),
            alias: String::new(),
        };
        let here = Checkout {
            root: mine.path().to_path_buf(),
            project: project.clone(),
            branch: None,
            remotes: vec![Remote {
                name: "origin".into(),
                url: String::new(),
                project,
            }],
        };
        let now = || {
            (
                run(mine.path(), &["branch", "--show-current"]),
                run(mine.path(), &["rev-parse", "HEAD"]),
            )
        };
        assert_eq!(here.take(7, Some("topic")).unwrap(), "topic");
        assert_eq!(now(), ("topic".into(), first.clone()));
        let upstream = run(mine.path(), &["rev-parse", "--abbrev-ref", "topic@{u}"]);
        assert_eq!(upstream, "origin/topic");
        // Of a fork: by its number.
        assert_eq!(here.take(7, None).unwrap(), "pr-7");
        assert_eq!(now(), ("pr-7".into(), first));
        // It moved on the server since.
        let second = commit("three");
        here.take(7, Some("topic")).unwrap();
        assert_eq!(now(), ("topic".into(), second));
        // Rewritten there: nothing here is lost.
        run(server.path(), &["reset", "-q", "--hard", "main"]);
        let third = commit("other");
        assert!(here.take(7, Some("topic")).is_err());
        assert_ne!(now().1, third);
        assert!(here.take(7, Some("--orphan")).is_err());
    }

    #[test]
    fn a_project_without_a_remote_is_fetched_as_its_fork_is() {
        let dir = repository(&[
            ("origin", "git@github.com:me/app.git"),
            ("old", "https://gitlab.com/me/app.git"),
        ]);
        let mut here = detect(dir.path()).unwrap();
        // Only the remotes of this forge.
        assert_eq!(here.remotes.len(), 1);
        assert_eq!(here.fetched_from().unwrap(), "origin");
        here.project.path = "team/app".into();
        assert_eq!(here.fetched_from().unwrap(), "git@github.com:team/app.git");
    }

    #[test]
    fn a_file_of_the_server_is_looked_for_in_the_repository_only() {
        let dir = repository(&[("origin", "git@gitlab.com:a/b.git")]);
        let here = detect(dir.path()).unwrap();
        let head = git(dir.path(), &["rev-parse", "HEAD"]).unwrap();
        assert!(here.file("a.txt").is_some());
        assert!(here.file("../a.txt").is_none() && here.file("/etc/passwd").is_none());
        assert!(here.file_as_in("a.txt", &head).is_some());
        assert!(here.file_as_in("a.txt", "--output=x").is_none());
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        assert!(here.file_as_in("a.txt", &head).is_none(), "changed since");
    }
}
