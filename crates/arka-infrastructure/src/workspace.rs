use std::path::Path;
use std::process::Command;

use arka_application::{WorkspaceError, WorkspaceInspector};
use arka_domain::{GitContext, WorkspaceContext};

/// Detects git repositories by shelling out to the `git` CLI.
///
/// Using the CLI (instead of parsing `.git` by hand) keeps worktrees,
/// submodules, detached HEAD and upstream tracking correct for free. It works
/// for local sessions; remote detection is a tracked backlog item.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitCliInspector;

impl WorkspaceInspector for GitCliInspector {
    fn inspect(&self, path: &Path) -> Result<WorkspaceContext, WorkspaceError> {
        let display_path = path.display().to_string();
        let Some(root) = git(path, &["rev-parse", "--show-toplevel"]) else {
            return Ok(WorkspaceContext::new(display_path, None));
        };

        let branch =
            git(path, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|| "HEAD".to_owned());
        let head = git(path, &["rev-parse", "--short", "HEAD"]);
        let dirty = git(path, &["status", "--porcelain"]).is_some_and(|status| !status.is_empty());
        let (ahead, behind) =
            git(path, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])
                .and_then(|counts| {
                    let mut parts = counts.split_whitespace();
                    let ahead = parts.next()?.parse().ok()?;
                    let behind = parts.next()?.parse().ok()?;
                    Some((ahead, behind))
                })
                .unwrap_or((0, 0));

        Ok(WorkspaceContext::new(
            display_path,
            Some(GitContext::new(root, branch, head, dirty, ahead, behind)),
        ))
    }
}

fn git(path: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(path).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git_ok(path: &Path, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(path).args(args).status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn plain_directory_is_not_a_repo() {
        let dir = std::env::temp_dir().join(format!("arka-no-repo-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let context = GitCliInspector.inspect(&dir).unwrap();
        assert!(!context.is_repo());
        assert_eq!(context.git(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_repo_branch_and_dirty_state() {
        let dir = std::env::temp_dir().join(format!("arka-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git_ok(&dir, &["init", "-q"]);
        git_ok(&dir, &["config", "user.email", "test@arka.dev"]);
        git_ok(&dir, &["config", "user.name", "Arka Test"]);
        fs::write(dir.join("README.md"), "hola").unwrap();
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-qm", "init"]);

        let clean = GitCliInspector.inspect(&dir).unwrap();
        assert!(clean.is_repo());
        let git = clean.git().unwrap();
        assert!(!git.branch().is_empty());
        assert!(!git.is_dirty());

        fs::write(dir.join("nuevo.txt"), "cambio").unwrap();
        let dirty = GitCliInspector.inspect(&dir).unwrap();
        assert!(dirty.git().unwrap().is_dirty());
        assert!(dirty.git().unwrap().summary().contains('*'));

        let _ = fs::remove_dir_all(&dir);
    }
}
