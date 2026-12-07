//! The diff of a file of a pull request, as the panel shows it. The server
//! gives it with three lines of context; to read it otherwise (more context,
//! blanks left out) or when the server left it out, git makes it again from
//! the two versions of the file.

use std::process::Command;

use crate::api::FileDiff;

/// How a diff is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Lines of context.
    pub context: u32,
    pub ignore_blanks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            context: 3,
            ignore_blanks: false,
        }
    }
}

/// The diff of `file` between its two versions.
pub fn between(file: &FileDiff, old: &str, new: &str, how: Options) -> Result<String, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    for (name, text) in [("old", old), ("new", new)] {
        std::fs::write(dir.path().join(name), text).map_err(|e| e.to_string())?;
    }
    let mut git = Command::new("git");
    git.args(["diff", "--no-index", "--no-color", "--no-ext-diff"])
        .args(["--no-textconv", "--src-prefix=a/", "--dst-prefix=b/"])
        .arg(format!("-U{}", how.context.min(1_000_000)));
    if how.ignore_blanks {
        git.arg("-w");
    }
    let out = git
        .args(["--", "old", "new"])
        .current_dir(dir.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .map_err(|e| e.to_string())?;
    // 1: the files differ.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // Its lines that name the files are of the copies: those of `file` take
    // their place.
    let hunks = text
        .find("\n@@ ")
        .map(|at| text[at + 1..].to_string())
        .or_else(|| {
            text.contains("\nBinary files ")
                .then(|| "Binary files differ\n".to_string())
        });
    Ok(FileDiff {
        diff: hunks.unwrap_or_default(),
        ..file.clone()
    }
    .patch())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> FileDiff {
        FileDiff {
            old_path: "src/a.rs".into(),
            new_path: "src/a.rs".into(),
            ..FileDiff::default()
        }
    }

    #[test]
    fn a_diff_is_made_again_with_more_context_or_without_the_blanks() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = "1\n2\n3\n4\n  5\n6\n7\n8\nnine\n";
        let usual = between(&file(), old, new, Options::default()).unwrap();
        assert!(usual.starts_with("diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n"));
        assert!(usual.contains("-5\n+  5\n") && !usual.contains("\n 1\n"));
        let whole = Options {
            context: u32::MAX,
            ..Options::default()
        };
        assert!(between(&file(), old, new, whole)
            .unwrap()
            .contains("\n 1\n"));
        let no_blanks = Options {
            ignore_blanks: true,
            ..Options::default()
        };
        let said = between(&file(), old, new, no_blanks).unwrap();
        assert!(!said.contains("+  5") && said.contains("+nine"));
    }

    #[test]
    fn a_new_file_a_binary_one_and_one_without_changes_are_told() {
        let new = FileDiff {
            new_file: true,
            ..file()
        };
        let said = between(&new, "", "x\n", Options::default()).unwrap();
        assert!(said.contains("--- /dev/null\n+++ b/src/a.rs\n@@ -0,0 +1 @@\n+x\n"));
        let said = between(&file(), "a\0b", "a\0c", Options::default()).unwrap();
        assert!(said.contains("\nBinary files "));
        let said = between(&file(), "same\n", "same\n", Options::default()).unwrap();
        assert!(!said.contains("@@"));
    }
}
