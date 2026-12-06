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
    /// Not committed yet: it can be checked and committed. A worktree session also lists
    /// files already committed on its branch since the base.
    pub dirty: bool,
}

/// Where the checked-out branch stands against its remote.
#[derive(Debug, Default, PartialEq, serde::Serialize, specta::Type)]
pub struct BranchState {
    /// None when HEAD is detached.
    pub branch: Option<String>,
    /// e.g. `origin/feat-x`; None before the first push.
    pub upstream: Option<String>,
    /// Commits the upstream doesn't have yet (0 without an upstream).
    pub ahead: u32,
    /// Where Push sends it: the upstream's remote, else `origin`, else the only remote.
    pub remote: Option<String>,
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
                    dirty: false,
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
                dirty: true,
            });
        }
        // Uncommitted = differs from HEAD. A file reverted to the base content after a
        // commit is uncommitted but has no diff from base: list it with zero counts.
        let status = self.run(
            root,
            &[
                "status",
                "--porcelain",
                "-z",
                "--no-renames",
                "--untracked-files=no",
            ],
        )?;
        for entry in status.split('\0').filter(|e| e.len() > 3) {
            let (xy, path) = entry.split_at(3);
            match files.iter_mut().find(|f| f.path == path) {
                Some(f) => f.dirty = true,
                None => files.push(FileChange {
                    path: path.to_owned(),
                    status: xy.trim().chars().next().unwrap_or('M').to_string(),
                    added: Some(0),
                    removed: Some(0),
                    dirty: true,
                }),
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    /// The checked-out branch's name; None when HEAD is detached.
    pub fn current_branch(&self, dir: &Path) -> Option<String> {
        let out = self
            .run_ok(dir, &["symbolic-ref", "--short", "-q", "HEAD"], &[0, 1])
            .ok()?;
        Some(out.trim().to_owned()).filter(|b| !b.is_empty())
    }

    /// Commits exactly `files` (paths from `changes`), whatever else is staged. Runs the
    /// user's hooks; a failing hook's message comes back as the error.
    pub fn commit(&self, root: &Path, files: &[String], message: &str) -> Result<()> {
        if message.trim().is_empty() {
            return Err("Write a commit message first.".into());
        }
        if files.is_empty() {
            return Err("Check at least one file.".into());
        }
        for f in files {
            in_repo(f)?;
        }
        let paths: Vec<&str> = files.iter().map(String::as_str).collect();
        // `add -A` picks up new and deleted files; `commit -- <paths>` leaves other staged
        // work out of this commit.
        self.run(root, &[&["add", "-A", "--"][..], &paths].concat())?;
        self.run(
            root,
            &[&["commit", "-q", "-m", message, "--"][..], &paths].concat(),
        )
        .map(drop)
    }

    pub fn branch_state(&self, root: &Path) -> Result<BranchState> {
        let Some(branch) = self.current_branch(root) else {
            return Ok(BranchState::default());
        };
        let upstream = self
            .run(
                root,
                &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
            )
            .ok()
            .map(|u| u.trim().to_owned());
        let ahead = match &upstream {
            Some(_) => self
                .run(root, &["rev-list", "--count", "@{u}..HEAD"])?
                .trim()
                .parse()
                .unwrap_or(0),
            None => 0,
        };
        let key = format!("branch.{branch}.remote");
        let remote = match self.run(root, &["config", "--get", &key]) {
            Ok(r) => Some(r.trim().to_owned()),
            Err(_) => {
                let remotes = self.run(root, &["remote"])?;
                let names: Vec<&str> = remotes.lines().collect();
                names
                    .iter()
                    .find(|r| **r == "origin")
                    .or(names.first().filter(|_| names.len() == 1))
                    .map(|r| r.to_string())
            }
        };
        Ok(BranchState {
            branch: Some(branch),
            upstream,
            ahead,
            remote,
        })
    }

    /// Pushes the checked-out branch, setting its upstream on the first push.
    pub fn push(&self, root: &Path) -> Result<()> {
        let st = self.branch_state(root)?;
        let branch = st.branch.ok_or("Not on a branch.")?;
        if st.upstream.is_some() {
            return self.run(root, &["push", "-q"]).map(drop);
        }
        let remote = st
            .remote
            .ok_or("This repository has no remote to push to.")?;
        self.run(root, &["push", "-q", "-u", &remote, &branch])
            .map(drop)
    }

    pub fn remote_url(&self, root: &Path, remote: &str) -> Result<String> {
        Ok(self
            .run(root, &["remote", "get-url", remote])?
            .trim()
            .to_owned())
    }

    /// Unified patch for one file from `changes`. New files diff against nothing.
    pub fn file_diff(
        &self,
        root: &Path,
        base: &str,
        path: &str,
        untracked: bool,
    ) -> Result<String> {
        in_repo(path)?;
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

/// A path from `changes`: relative and inside the repository.
fn in_repo(path: &str) -> Result<()> {
    let p = Path::new(path);
    if path.is_empty() || p.is_absolute() || p.components().any(|c| c == Component::ParentDir) {
        return Err(format!("not a path in this repository: {path}"));
    }
    Ok(())
}

/// GitHub's "open a pull request" page for `head` into `base` (None: the default branch).
/// None when the remote isn't on github.com.
pub fn github_compare_url(remote_url: &str, base: Option<&str>, head: &str) -> Option<String> {
    let rest = remote_url
        .strip_prefix("git@github.com:")
        .or_else(|| remote_url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| remote_url.strip_prefix("https://github.com/"))?;
    let repo = rest.trim_end_matches('/').trim_end_matches(".git");
    if repo.split('/').count() != 2 || repo.contains(char::is_whitespace) {
        return None;
    }
    // Branch names may hold `#` or `%`, which a URL would misread.
    let enc = |b: &str| b.replace('%', "%25").replace('#', "%23");
    let range = match base {
        Some(b) => format!("{}...{}", enc(b), enc(head)),
        None => enc(head),
    };
    Some(format!(
        "https://github.com/{repo}/compare/{range}?expand=1"
    ))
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
        let dirty: Vec<_> = files
            .iter()
            .filter(|f| f.dirty)
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(dirty, ["a.txt", "blob.bin", "gone.txt", "new.rs"]);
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

    #[test]
    fn commit_checked_files_then_push() {
        let (root, env) = setup();
        let git = Git::new(&env);
        let repo = root.join("repo");
        let sh = |dir: &Path, args: &[&str]| git.run(dir, args).unwrap();
        sh(&root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        sh(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("keep.txt"), "k\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "g\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "init"]);
        assert_eq!(git.current_branch(&repo).as_deref(), Some("main"));
        let st = git.branch_state(&repo).unwrap();
        assert_eq!((st.upstream, st.remote), (None, None), "no remote yet");
        assert!(git.push(&repo).unwrap_err().contains("no remote"));
        let url = root.join("remote.git");
        sh(&repo, &["remote", "add", "origin", url.to_str().unwrap()]);

        // Checked: a new file and a deletion. Unchecked: an edit, plus something the agent
        // staged itself. Only the checked two land in the commit.
        std::fs::write(repo.join("new.txt"), "n\n").unwrap();
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::write(repo.join("keep.txt"), "changed\n").unwrap();
        std::fs::write(repo.join("staged.txt"), "s\n").unwrap();
        sh(&repo, &["add", "staged.txt"]);
        assert!(
            git.commit(&repo, &["new.txt".into()], " ").is_err(),
            "empty message"
        );
        assert!(git.commit(&repo, &[], "x").is_err(), "nothing checked");
        assert!(git.commit(&repo, &["../x".into()], "x").is_err());
        git.commit(
            &repo,
            &["new.txt".into(), "gone.txt".into()],
            "feat: add new",
        )
        .unwrap();
        let shown = sh(&repo, &["show", "--name-status", "--format=%s", "HEAD"]);
        assert_eq!(shown.trim(), "feat: add new\n\nD\tgone.txt\nA\tnew.txt");
        let left = sh(&repo, &["status", "--porcelain"]);
        assert_eq!(
            left, " M keep.txt\nA  staged.txt\n",
            "the rest is untouched"
        );

        let st = git.branch_state(&repo).unwrap();
        assert_eq!(
            (st.upstream.as_deref(), st.remote.as_deref()),
            (None, Some("origin"))
        );
        git.push(&repo).unwrap();
        let st = git.branch_state(&repo).unwrap();
        assert_eq!((st.upstream.as_deref(), st.ahead), (Some("origin/main"), 0));
        sh(&repo, &["commit", "-qm", "more"]); // staged.txt
        assert_eq!(git.branch_state(&repo).unwrap().ahead, 1);
        git.push(&repo).unwrap();
        assert_eq!(git.branch_state(&repo).unwrap().ahead, 0);
        assert_eq!(
            git.remote_url(&repo, "origin").unwrap(),
            url.to_str().unwrap()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn github_compare_urls() {
        let want = Some("https://github.com/o/r/compare/main...feat/x?expand=1".to_owned());
        for remote in [
            "git@github.com:o/r.git",
            "https://github.com/o/r.git",
            "https://github.com/o/r",
            "ssh://git@github.com/o/r.git",
        ] {
            assert_eq!(
                github_compare_url(remote, Some("main"), "feat/x"),
                want,
                "{remote}"
            );
        }
        assert_eq!(
            github_compare_url("git@github.com:o/r.git", None, "a#1").as_deref(),
            Some("https://github.com/o/r/compare/a%231?expand=1")
        );
        assert_eq!(
            github_compare_url("git@gitlab.com:o/r.git", None, "x"),
            None
        );
        assert_eq!(github_compare_url("/tmp/remote.git", None, "x"), None);
    }
}
