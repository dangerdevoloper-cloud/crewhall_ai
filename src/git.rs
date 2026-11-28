//! Thin wrappers over the git CLI. Every call names its directory; nothing depends on the process cwd.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Run git in `dir` and return trimmed stdout; fails with git's stderr.
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed in {}: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Run git and report only whether it succeeded.
pub fn ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Root of the main checkout, also when `dir` is inside a linked worktree.
pub fn main_root(dir: &Path) -> Result<PathBuf> {
    let common = run(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let common = PathBuf::from(common);
    if common.file_name().is_some_and(|n| n == ".git")
        && let Some(parent) = common.parent()
    {
        return Ok(parent.to_path_buf());
    }
    // A bare repository or an unusual layout: fall back to this checkout's top level.
    Ok(PathBuf::from(run(dir, &["rev-parse", "--show-toplevel"])?))
}

pub fn sha(dir: &Path, rev: &str) -> Result<String> {
    run(dir, &["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
}

pub fn branch_exists(dir: &Path, branch: &str) -> bool {
    ok(
        dir,
        &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")],
    )
}

/// The default branch of the main checkout: `main` if it exists, else `master`.
pub fn main_branch(dir: &Path) -> Result<String> {
    for b in ["main", "master"] {
        if branch_exists(dir, b) {
            return Ok(b.to_string());
        }
    }
    bail!("no main or master branch in {}", dir.display())
}

/// Create `path` as a new worktree on a new `branch` from `base`.
pub fn worktree_add(root: &Path, path: &Path, branch: &str, base: &str) -> Result<()> {
    let p = path.to_string_lossy();
    run(root, &["worktree", "add", "-b", branch, &p, base]).map(|_| ())
}

/// Create a detached worktree at `rev` (used for gate scratch folders).
pub fn worktree_add_detached(root: &Path, path: &Path, rev: &str) -> Result<()> {
    let p = path.to_string_lossy();
    run(root, &["worktree", "add", "--detach", &p, rev]).map(|_| ())
}

pub fn worktree_remove(root: &Path, path: &Path) -> Result<()> {
    let p = path.to_string_lossy();
    run(root, &["worktree", "remove", "--force", &p]).map(|_| ())
}

/// True when the checkout has no staged or unstaged changes to tracked files.
pub fn is_clean(dir: &Path) -> Result<bool> {
    Ok(run(dir, &["status", "--porcelain", "--untracked-files=no"])?.is_empty())
}

#[cfg(test)]
pub mod testing {
    //! A throwaway repository for tests: `main` with one commit, identity set locally.
    use super::*;

    /// The repository sits at `<tempdir>/repo`, so sibling folders a command creates (worker worktrees at
    /// `<tempdir>/repo-crew`) stay inside the temp dir and vanish with it.
    pub struct TestRepo {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl TestRepo {
        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    pub fn repo() -> TestRepo {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir_all(&path).unwrap();
        let p = path.as_path();
        run(p, &["init", "-q", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "Test"]).unwrap();
        run(p, &["config", "user.email", "test@example.invalid"]).unwrap();
        run(p, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(p.join("README.md"), "test\n").unwrap();
        run(p, &["add", "README.md"]).unwrap();
        run(p, &["commit", "-q", "-m", "start"]).unwrap();
        TestRepo { _dir: dir, path }
    }

    pub fn commit_file(dir: &Path, name: &str, body: &str) -> String {
        let f = dir.join(name);
        if let Some(parent) = f.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&f, body).unwrap();
        run(dir, &["add", name]).unwrap();
        run(dir, &["commit", "-q", "-m", &format!("change {name}")]).unwrap();
        sha(dir, "HEAD").unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn main_root_is_found_from_a_linked_worktree() {
        let r = repo();
        let wt = r.path().join("wt");
        worktree_add(r.path(), &wt, "feat/x", "main").unwrap();
        let root = main_root(&wt).unwrap();
        assert_eq!(root.canonicalize().unwrap(), r.path().canonicalize().unwrap());
        assert!(branch_exists(r.path(), "feat/x"));
        assert_eq!(main_branch(r.path()).unwrap(), "main");
    }

    #[test]
    fn clean_turns_false_after_an_edit() {
        let r = repo();
        assert!(is_clean(r.path()).unwrap());
        std::fs::write(r.path().join("README.md"), "changed\n").unwrap();
        assert!(!is_clean(r.path()).unwrap());
    }
}
