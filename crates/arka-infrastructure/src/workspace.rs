use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use arka_application::{WorkspaceError, WorkspaceInspector};
use arka_domain::{GitContext, WorkspaceContext};

/// Upper bound for one `git` invocation (ARK-603).
///
/// Local `git` is normally instant, but a giant repository or a cold network
/// filesystem can make it crawl. Bounding every call keeps the worker from
/// being stuck forever; the egui thread never waits because the whole
/// inspection already runs off-thread.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the bounded wait checks whether `git` finished.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Detects git repositories by shelling out to the `git` CLI.
///
/// Using the CLI (instead of parsing `.git` by hand) keeps worktrees,
/// submodules, detached HEAD and upstream tracking correct for free. It works
/// for local sessions; remote detection lives in [`crate::remote_git`].
#[derive(Debug, Clone, Copy, Default)]
pub struct GitCliInspector;

impl WorkspaceInspector for GitCliInspector {
    fn inspect(&self, path: &Path) -> Result<WorkspaceContext, WorkspaceError> {
        let display_path = path.display().to_string();
        let Some(root) = git(path, &["rev-parse", "--show-toplevel"])? else {
            return Ok(WorkspaceContext::new(display_path, None));
        };

        let branch =
            git(path, &["rev-parse", "--abbrev-ref", "HEAD"])?.unwrap_or_else(|| "HEAD".to_owned());
        let head = git(path, &["rev-parse", "--short", "HEAD"])?;
        let dirty = git(path, &["status", "--porcelain"])?.is_some_and(|status| !status.is_empty());
        let upstream =
            git(path, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"])?;
        // Without upstream there is no valid range: `HEAD...@{upstream}` fails
        // and would be reported as "0 ahead, 0 behind", the exact confusion
        // ARK-608 removes.
        let (ahead, behind) = match &upstream {
            Some(_) => git(path, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])?
                .and_then(|counts| parse_counts(&counts))
                .unwrap_or((0, 0)),
            None => (0, 0),
        };

        Ok(WorkspaceContext::new(
            display_path,
            Some(GitContext::new(root, branch, head, dirty, ahead, behind).with_upstream(upstream)),
        ))
    }
}

fn parse_counts(counts: &str) -> Option<(usize, usize)> {
    let mut parts = counts.split_whitespace();
    let ahead = parts.next()?.parse().ok()?;
    let behind = parts.next()?.parse().ok()?;
    Some((ahead, behind))
}

/// Runs `git -C <path> <args>` bounded by [`GIT_TIMEOUT`].
///
/// `Ok(None)` means "not a repo / git refused / git is not installed", while a
/// timeout is an explicit error so the UI can explain why nothing was detected.
fn git(path: &Path, args: &[&str]) -> Result<Option<String>, WorkspaceError> {
    let mut command = Command::new("git");
    command.arg("-C").arg(path).args(args);
    run_with_timeout(command, GIT_TIMEOUT)
}

/// Runs `command` and returns its trimmed stdout, or `None` when it could not
/// start, failed or printed nothing.
///
/// stdout is drained from a helper thread while the child is polled, so a large
/// `git status --porcelain` cannot fill the pipe and deadlock the wait. On
/// timeout the child is killed and reaped before returning.
fn run_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<Option<String>, WorkspaceError> {
    let mut child =
        match command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
            Ok(child) => child,
            // `git` missing or not executable: behave like "cannot inspect".
            Err(_) => return Ok(None),
        };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(None);
    };
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // Closing the pipes on kill ends the reader thread.
                let _ = reader.join();
                return Err(timeout_error(timeout));
            }
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Ok(None);
            }
        }
    };

    let output = reader.join().unwrap_or_default();
    if !status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output).trim().to_owned();
    if text.is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

fn timeout_error(timeout: Duration) -> WorkspaceError {
    WorkspaceError::new(format!(
        "la inspección local de git superó el tiempo límite de {} s",
        timeout.as_secs()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Unique temp directory so parallel tests never share a repo.
    fn temp_dir(label: &str) -> std::path::PathBuf {
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("arka-{label}-{}-{serial}", std::process::id()))
    }

    fn git_ok(path: &Path, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(path).args(args).status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git_ok(dir, &["init", "-q"]);
        git_ok(dir, &["config", "user.email", "test@arka.dev"]);
        git_ok(dir, &["config", "user.name", "Arka Test"]);
        fs::write(dir.join("README.md"), "hola").unwrap();
        git_ok(dir, &["add", "."]);
        git_ok(dir, &["commit", "-qm", "init"]);
    }

    #[test]
    fn plain_directory_is_not_a_repo() {
        let dir = temp_dir("no-repo");
        fs::create_dir_all(&dir).unwrap();
        let context = GitCliInspector.inspect(&dir).unwrap();
        assert!(!context.is_repo());
        assert_eq!(context.git(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_repo_branch_and_dirty_state() {
        let dir = temp_dir("git");
        init_repo(&dir);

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

    #[test]
    fn a_branch_without_upstream_reports_it_explicitly() {
        let dir = temp_dir("git-no-upstream");
        init_repo(&dir);

        let workspace = GitCliInspector.inspect(&dir).unwrap();
        let git = workspace.git().unwrap();
        assert!(!git.has_upstream());
        assert_eq!(git.upstream(), None);
        assert_eq!((git.ahead(), git.behind()), (0, 0));
        assert!(git.summary().contains("sin upstream"), "resumen: {}", git.summary());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tracking_branch_reports_its_upstream_and_counts() {
        let dir = temp_dir("git-upstream");
        let remote = temp_dir("git-upstream-remote");
        fs::create_dir_all(&remote).unwrap();
        git_ok(&remote, &["init", "-q", "--bare"]);
        init_repo(&dir);
        git_ok(&dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git_ok(&dir, &["push", "-q", "-u", "origin", "HEAD"]);

        let synced = GitCliInspector.inspect(&dir).unwrap();
        let git = synced.git().unwrap();
        assert!(git.has_upstream());
        let upstream = git.upstream().unwrap();
        assert!(upstream.starts_with("origin/"), "upstream inesperado: {upstream}");
        assert_eq!((git.ahead(), git.behind()), (0, 0));
        assert!(!git.summary().contains("sin upstream"), "resumen: {}", git.summary());

        fs::write(dir.join("otro.txt"), "cambio").unwrap();
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-qm", "avance"]);
        let ahead = GitCliInspector.inspect(&dir).unwrap();
        let git = ahead.git().unwrap();
        assert_eq!(git.ahead(), 1);
        assert_eq!(git.behind(), 0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&remote);
    }

    #[test]
    fn a_command_that_outlives_the_timeout_is_killed() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 5"]);
        let started = Instant::now();

        let error = run_with_timeout(command, Duration::from_millis(50))
            .expect_err("un comando lento debe agotar el tiempo límite");

        assert!(error.0.contains("tiempo límite"), "mensaje inesperado: {}", error.0);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "la espera no quedó acotada: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_successful_command_returns_trimmed_stdout() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf '  hola\\n'"]);

        let output = run_with_timeout(command, Duration::from_secs(5)).unwrap();
        assert_eq!(output.as_deref(), Some("hola"));
    }

    #[test]
    fn a_failing_or_missing_command_is_reported_as_none() {
        let mut failing = Command::new("sh");
        failing.args(["-c", "exit 3"]);
        assert_eq!(run_with_timeout(failing, Duration::from_secs(5)).unwrap(), None);

        let mut missing = Command::new("arka-command-that-does-not-exist");
        missing.arg("--version");
        assert_eq!(run_with_timeout(missing, Duration::from_secs(5)).unwrap(), None);
    }
}
