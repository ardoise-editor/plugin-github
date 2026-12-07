# GitHub — an Ardoise Editor plugin

GitHub (github.com or GitHub Enterprise) in [Ardoise Editor](https://github.com/ardoise-editor/ardoise), as a tab of the Git panel. It works with or without the Git plugin, and needs `git` and Ardoise 2.21 or later.

- **Pull requests**: the open, merged or closed ones, everyone's, mine or those to review, searched by words or number; make one (draft or not) from the branch checked out (from a fork too), with its reviewers and labels; read one with its description, its files and their diffs in the panel, its comments and reviews (comment a line of the diff, answer, resolve), its checks, those of GitHub Actions and the others; edit it, mark it as draft or ready, approve or request changes, update its branch, merge (a merge commit, squash or rebase, as the repository allows; the branch is deleted when you tick it), close, reopen; check out its branch. GitHub does not delete pull requests.
- **Actions**: the latest runs, their jobs and logs; start a workflow by hand (those with `workflow_dispatch`), with the values it asks for; rerun, cancel, delete a run, rerun a job.
- **Tags and releases**: list, create (annotated with a message), delete a tag; publish a release of it, edit or delete it; GitHub can write its notes.

The diff of a pull request is the one of the Git panel: side by side or unified, the next and previous change and file, more context up to the whole file, blanks ignored, the file opened in the editor.

The “+” of a line pointed at, a click on its number or its right-click menu comment it; a line with a discussion has a mark there.

The repository on show is the one of the file in front; the menu of its name switches to another of the projects open in the editor. A file of another forge leaves it on show. For a fork, the same menu switches to the repository it is a fork of, and remembers it. It is the one of the remote on GitHub, `origin` first. When the remotes are on another forge (GitLab, Bitbucket…), the panel says so: no token is asked for, and none is sent there. For each server a personal access token is asked for in the panel (a classic token with the `repo` and `workflow` scopes). It is kept in the system keychain (or a file only you can read when there is none) and **sent only to the server you typed it for**, over HTTPS.

A remote reached by a name of `~/.ssh/config` is looked at as the server it stands for. A name can have a token of its own, given in the settings: one for each account on the same server.

Everything opens in the browser too: the repository, a pull request, a run, a job, a check, a tag, a release.

Merging asks GitHub for the commit you saw: if the branch moved since, GitHub refuses.

## Build

```sh
cargo test
cargo build --release && mkdir -p bin && cp target/release/github bin/
```

## License

MIT
