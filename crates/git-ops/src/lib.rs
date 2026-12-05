//! Worktrees and diffs by running the user's own `git`: their config, hooks and
//! credentials, the same behavior as in their terminal (no libgit2). Tauri-free.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

pub type Result<T> = std::result::Result<T, String>;

/// What deleting a worktree session would lose.
#[derive(Debug, Default, PartialEq, serde::Serialize, specta::Type)]
pub struct Losses {
    /// Changed or new files in the worktree (ignored files don't count).
    pub uncommitted: u32,
    /// Commits that exist only on this branch.
    pub unmerged: u32,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, specta::Type)]
pub struct FileChange {
    /// Relative to the repository's top folder.
    pub path: String,
    /// git's letter (A, M, D, T), or `?` for a new untracked file.
    pub status: String,
    /// None for binary files.
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

/// Runs `git` with the given environment (the user's login env, so PATH finds their git).
pub struct Git<'a> {
    env: &'a [(String, String)],
}

impl<'a> Git<'a> {
    pub fn new(env: &'a [(String, String)]) -> Self {
        Self { env }
    }

    /// stdout when git exits with one of `ok` codes; otherwise git's own message.
    fn run_ok(&self, dir: &Path, args: &[&str], ok: &[i32]) -> Result<String> {
        let out = Command::new("git")
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            // Reads never take or refresh the index lock: no fight with the agent's own git.
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if out.status.code().is_some_and(|c| ok.contains(&c)) {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if msg.is_empty() {
            format!("git {} failed", args[0])
        } else {
            msg
        })
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Result<String> {
        self.run_ok(dir, args, &[0])
    }

    /// The repository's top folder, if `dir` is inside one.
    pub fn toplevel(&self, dir: &Path) -> Option<PathBuf> {
        let out = self.run(dir, &["rev-parse", "--show-toplevel"]).ok()?;
        Some(PathBuf::from(out.trim_end_matches('\n')))
    }

    pub fn head(&self, dir: &Path) -> Result<String> {
        Ok(self
            .run(dir, &["rev-parse", "--verify", "HEAD"])?
            .trim()
            .to_owned())
    }

    /// git's own branch-name rules.
    pub fn check_branch(&self, dir: &Path, name: &str) -> Result<()> {
        match self.run(dir, &["check-ref-format", "--branch", name]) {
            Ok(out) if out.trim() == name => Ok(()),
            _ => Err(format!("“{name}” isn't a valid branch name.")),
        }
    }

    pub fn branch_exists(&self, repo: &Path, name: &str) -> bool {
        let r = format!("refs/heads/{name}");
        self.run(repo, &["show-ref", "--verify", "--quiet", &r])
            .is_ok()
    }

    /// A new worktree on a new branch at `base`. Never reuses a branch or a folder.
    pub fn add_worktree(&self, repo: &Path, path: &Path, branch: &str, base: &str) -> Result<()> {
        self.check_branch(repo, branch)?;
        if self.branch_exists(repo, branch) {
            return Err(format!("Branch {branch} already exists."));
        }
        if path.exists() {
            return Err(format!("{} already exists.", path.display()));
        }
        let p = path.to_str().ok_or("worktree path isn't UTF-8")?;
        self.run(repo, &["worktree", "add", "-b", branch, p, base])
            .map(drop)
    }

    pub fn losses(&self, repo: &Path, worktree: &Path, branch: &str) -> Result<Losses> {
        let uncommitted = if worktree.is_dir() {
            self.run(
                worktree,
                &["status", "--porcelain", "--untracked-files=all"],
            )?
            .lines()
            .count() as u32
        } else {
            0
        };
        let unmerged = if self.branch_exists(repo, branch) {
            let tip = format!("refs/heads/{branch}");
            let others = format!("--exclude={branch}");
            self.run(
                repo,
                &[
                    "rev-list",
                    "--count",
                    &tip,
                    "--not",
                    &others,
                    "--branches",
                    "--remotes",
                    "--tags",
                ],
            )?
            .trim()
            .parse()
            .unwrap_or(0)
        } else {
            0
        };
        Ok(Losses {
            uncommitted,
            unmerged,
        })
    }

    /// `force` only once the user confirmed losing what `losses` reported.
    pub fn remove_worktree(&self, repo: &Path, path: &Path, force: bool) -> Result<()> {
        if !path.exists() {
            // Already gone from disk: drop git's record of it.
            return self.run(repo, &["worktree", "prune"]).map(drop);
        }
        let p = path.to_str().ok_or("worktree path isn't UTF-8")?;
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(p);
        self.run(repo, &args).map(drop)
    }

    pub fn delete_branch(&self, repo: &Path, branch: &str, force: bool) -> Result<()> {
        if !self.branch_exists(repo, branch) {
            return Ok(());
        }
        let flag = if force { "-D" } else { "-d" };
        self.run(repo, &["branch", flag, branch]).map(drop)
    }

    /// Every file under `root` (a top folder) that differs from `base`, plus new files.
    pub fn changes(&self, root: &Path, base: &str) -> Result<Vec<FileChange>> {
        let out = self.run(
            root,
            &[
                "diff",
                "--raw",
                "--numstat",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                base,
                "--",
            ],
        )?;
        let mut letters = HashMap::new();
        let mut files = Vec::new();
        let mut tokens = out.split('\0').filter(|t| !t.is_empty());
        while let Some(t) = tokens.next() {
            if let Some(raw) = t.strip_prefix(':') {
                // :old_mode new_mode old_sha new_sha STATUS \0 path
                let letter = raw.rsplit(' ').next().unwrap_or("M");
                if let Some(path) = tokens.next() {
                    letters.insert(path, letter[..1].to_owned());
                }
            } else if let Some((added, rest)) = t.split_once('\t')
                && let Some((removed, path)) = rest.split_once('\t')
            {
                files.push(FileChange {
                    path: path.to_owned(),
                    status: letters.get(path).cloned().unwrap_or_else(|| "M".into()),
                    added: added.parse().ok(),
                    removed: removed.parse().ok(),
                });
            }
        }
        let untracked = self.run(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        for path in untracked.split('\0').filter(|p| !p.is_empty()) {
            let added = line_count(&root.join(path));
            files.push(FileChange {
                path: path.to_owned(),
                status: "?".into(),
                removed: added.map(|_| 0),
                added,
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    /// Unified patch for one file from `changes`. New files diff against nothing.
    pub fn file_diff(
        &self,
        root: &Path,
        base: &str,
        path: &str,
        untracked: bool,
    ) -> Result<String> {
        let p = Path::new(path);
        if p.is_absolute() || p.components().any(|c| c == Component::ParentDir) {
            return Err(format!("not a path in this repository: {path}"));
        }
        let common = ["--no-color", "--no-ext-diff", "--no-textconv"];
        if untracked {
            let args = [
                &["diff", "--no-index"][..],
                &common,
                &["--", "/dev/null", path],
            ]
            .concat();
            // --no-index exits 1 when the files differ, which they always do here.
            self.run_ok(root, &args, &[0, 1])
        } else {
            let args = [&["diff", "--no-renames"][..], &common, &[base, "--", path]].concat();
            self.run(root, &args)
        }
    }
}

/// Lines in a text file; None if it looks binary (a NUL in the first 8 KB, as git checks).
fn line_count(path: &Path) -> Option<u32> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut lines = 0u32;
    let mut first = true;
    let mut last = b'\n';
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if first && buf[..n.min(8000)].contains(&0) {
            return None;
        }
        first = false;
        lines += buf[..n].iter().filter(|&&b| b == b'\n').count() as u32;
        last = buf[n - 1];
    }
    Some(lines + u32::from(last != b'\n'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway repo with git isolated from the user's config (no signing, no hooks).
    fn setup() -> (PathBuf, Vec<(String, String)>) {
        let root = std::env::temp_dir().join(format!(
            "agentcode-git-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let env: Vec<(String, String)> = [
            ("PATH", std::env::var("PATH").unwrap()),
            ("HOME", root.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", "t".into()),
            ("GIT_AUTHOR_EMAIL", "t@t".into()),
            ("GIT_COMMITTER_NAME", "t".into()),
            ("GIT_COMMITTER_EMAIL", "t@t".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        (root, env)
    }

    #[test]
    fn worktree_lifecycle_diff_and_losses() {
        let (root, env) = setup();
        let git = Git::new(&env);
        let repo = root.join("repo");
        let sh = |dir: &Path, args: &[&str]| git.run(dir, args).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "x\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "init"]);
        let base = git.head(&repo).unwrap();
        assert_eq!(git.toplevel(&repo).unwrap(), repo.canonicalize().unwrap());
        assert!(git.toplevel(&root).is_none());

        assert!(git.check_branch(&repo, "bad..name").is_err());
        assert!(git.check_branch(&repo, "-x").is_err());
        let wt = root.join("wt/agentcode/x");
        git.add_worktree(&repo, &wt, "agentcode/x", &base).unwrap();
        let again = git.add_worktree(&repo, &root.join("wt2"), "agentcode/x", &base);
        assert!(
            again.unwrap_err().contains("already exists"),
            "never reuses a branch"
        );
        assert_eq!(
            git.losses(&repo, &wt, "agentcode/x").unwrap(),
            Losses::default()
        );

        // A commit, an edit, a deletion and a new file: all of it is "since base".
        std::fs::write(wt.join("a.txt"), "one\n2\n3\n").unwrap();
        sh(&wt, &["commit", "-qam", "edit"]);
        std::fs::write(wt.join("a.txt"), "one\n2\n3\nfour\n").unwrap();
        std::fs::remove_file(wt.join("gone.txt")).unwrap();
        std::fs::write(wt.join("new.rs"), "fn main() {}").unwrap();
        std::fs::write(wt.join("blob.bin"), [0u8, 1, 2]).unwrap();
        let files = git.changes(&wt, &base).unwrap();
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.status.as_str(), f.added, f.removed))
            .collect();
        assert_eq!(
            summary,
            [
                ("a.txt", "M", Some(3), Some(1)),
                ("blob.bin", "?", None, None),
                ("gone.txt", "D", Some(0), Some(1)),
                ("new.rs", "?", Some(1), Some(0)),
            ]
        );
        let patch = git.file_diff(&wt, &base, "a.txt", false).unwrap();
        assert!(patch.contains("-two\n+2\n+3\n+four"), "{patch}");
        let patch = git.file_diff(&wt, &base, "new.rs", true).unwrap();
        assert!(patch.contains("+fn main() {}"), "{patch}");
        assert!(git.file_diff(&wt, &base, "../repo/a.txt", true).is_err());
        assert_eq!(
            git.losses(&repo, &wt, "agentcode/x").unwrap(),
            Losses {
                uncommitted: 4,
                unmerged: 1
            }
        );

        // Normal safety first; force only after the user confirmed.
        assert!(git.remove_worktree(&repo, &wt, false).is_err());
        assert!(wt.exists());
        git.remove_worktree(&repo, &wt, true).unwrap();
        assert!(!wt.exists());
        assert!(git.delete_branch(&repo, "agentcode/x", false).is_err());
        git.delete_branch(&repo, "agentcode/x", true).unwrap();
        assert!(!git.branch_exists(&repo, "agentcode/x"));
        git.delete_branch(&repo, "agentcode/x", false).unwrap(); // already gone: fine

        // A worktree deleted by hand: removing just forgets it.
        let wt = root.join("wt/y");
        git.add_worktree(&repo, &wt, "y", &base).unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        git.remove_worktree(&repo, &wt, false).unwrap();
        git.delete_branch(&repo, "y", false).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
