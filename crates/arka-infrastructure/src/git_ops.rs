use std::{
    io::Read,
    process::{Command, Stdio},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use arka_application::{GitBranch, GitFileChange, GitOperations, GitOpsError};

/// Upper bound for one interactive `git` invocation (ARK-603).
///
/// Stage, unstage and commit are normally instant on local repositories, but a
/// giant tree or a cold network filesystem can crawl. The same bound as
/// `workspace.rs` keeps the UI thread from waiting forever.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the bounded wait checks whether `git` finished.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Runs local `git` subcommands for status, diff, stage, unstage and commit.
///
/// Every invocation uses `git -C <root>` with separate arguments (never a
/// shell), so a file name or commit message with spaces, quotes or `$` is
/// passed literally. Remote operations are out of scope for now (ARK-601).
#[derive(Debug, Clone, Copy, Default)]
pub struct CliGitOperations;

impl GitOperations for CliGitOperations {
    fn status(&self, root: &str) -> Result<Vec<GitFileChange>, GitOpsError> {
        let output = run_git(root, &["status", "--porcelain=v1"])?;
        Ok(parse_status(&output))
    }

    fn diff(&self, root: &str, file: &str, staged: bool) -> Result<String, GitOpsError> {
        let mut args = vec!["diff", "--no-color"];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        args.push(file);
        run_git(root, &args)
    }

    fn stage(&self, root: &str, file: &str) -> Result<(), GitOpsError> {
        run_git(root, &["add", "--", file]).map(|_| ())
    }

    fn unstage(&self, root: &str, file: &str) -> Result<(), GitOpsError> {
        run_git(root, &["restore", "--staged", "--", file]).map(|_| ())
    }

    fn commit(&self, root: &str, message: &str) -> Result<String, GitOpsError> {
        if message.trim().is_empty() {
            return Err(GitOpsError::new("el mensaje de commit no puede estar vacío"));
        }
        run_git(root, &["commit", "-m", message])
    }

    fn branches(&self, root: &str) -> Result<Vec<GitBranch>, GitOpsError> {
        // `%(HEAD)` is `*` for the branch HEAD points at and empty otherwise.
        // The NUL separator keeps branch names with spaces parseable.
        let output =
            run_git(root, &["for-each-ref", "--format=%(refname:short)%00%(HEAD)", "refs/heads"])?;
        Ok(parse_branches(&output))
    }

    fn checkout(&self, root: &str, branch: &str, create: bool) -> Result<(), GitOpsError> {
        let branch = branch.trim();
        validate_branch_name(branch)?;
        let args: Vec<&str> =
            if create { vec!["switch", "-c", branch] } else { vec!["switch", branch] };
        match run_git(root, &args) {
            Ok(_) => Ok(()),
            // `git switch` landed in 2.23; older installations fall back to
            // `checkout`, which has supported the same shape for ages.
            Err(error) if switch_unsupported(&error) => {
                let fallback: Vec<&str> =
                    if create { vec!["checkout", "-b", branch] } else { vec!["checkout", branch] };
                run_git(root, &fallback).map(|_| ())
            }
            Err(error) => Err(error),
        }
    }
}

/// Parses `for-each-ref --format=%(refname:short)%00%(HEAD)` output.
fn parse_branches(output: &str) -> Vec<GitBranch> {
    output
        .lines()
        .filter_map(|line| {
            let (name, head) = line.split_once('\0')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(GitBranch { name: name.to_owned(), current: head.trim() == "*" })
        })
        .collect()
}

/// Rejects names that cannot be a single literal `git` argument.
///
/// Whitespace and control characters would be split or mangled by the CLI, and
/// a leading `-` would be parsed as an option. The adapter never passes the
/// name through a shell, so quoting is not an option here.
fn validate_branch_name(branch: &str) -> Result<(), GitOpsError> {
    if branch.is_empty() {
        return Err(GitOpsError::new("el nombre de la rama no puede estar vacío"));
    }
    if branch.starts_with('-') {
        return Err(GitOpsError::new("el nombre de la rama no puede empezar por guion"));
    }
    if branch.chars().any(|character| character.is_whitespace() || character.is_control()) {
        return Err(GitOpsError::new(
            "el nombre de la rama no puede tener espacios ni caracteres de control",
        ));
    }
    Ok(())
}

/// True when the failure means `git switch` is not available in this
/// installation, which is the only case where the `checkout` fallback helps.
fn switch_unsupported(error: &GitOpsError) -> bool {
    let message = error.0.to_lowercase();
    message.contains("switch")
        && (message.contains("not a git command") || message.contains("unknown subcommand"))
}

/// Parses `git status --porcelain=v1`.
///
/// Each line is `XY PATH`. `X` describes the index side and `Y` the working
/// tree side, so `MM` yields two entries (staged and unstaged) for the same
/// path. Untracked paths (`??`) yield a single unstaged entry.
fn parse_status(output: &str) -> Vec<GitFileChange> {
    let mut changes = Vec::new();
    for line in output.lines() {
        let mut chars = line.chars();
        let (Some(index_status), Some(worktree_status)) = (chars.next(), chars.next()) else {
            continue;
        };
        // `XY` plus a separating space precedes the path.
        let path: String = chars.skip(1).collect();
        if path.is_empty() {
            continue;
        }

        if index_status == '?' && worktree_status == '?' {
            changes.push(GitFileChange {
                path,
                status: "sin seguimiento".to_owned(),
                staged: false,
            });
            continue;
        }

        // Renames and copies read `old -> new`; the new path is the one that
        // exists in the working tree.
        let path = match path.find(" -> ") {
            Some(index) => path[index + 4..].to_owned(),
            None => path,
        };

        if let Some(status) = status_label(index_status) {
            changes.push(GitFileChange { path: path.clone(), status, staged: true });
        }
        if let Some(status) = status_label(worktree_status) {
            changes.push(GitFileChange { path, status, staged: false });
        }
    }
    changes
}

/// Spanish label for one porcelain status code. `None` means "no change on
/// this side" (` ` or `?`, the latter handled as untracked).
fn status_label(code: char) -> Option<String> {
    let label = match code {
        ' ' | '?' => return None,
        'M' => "modificado",
        'A' => "añadido",
        'D' => "eliminado",
        'R' => "renombrado",
        'C' => "copiado",
        'U' => "conflicto",
        'T' => "tipo cambiado",
        _ => "cambiado",
    };
    Some(label.to_owned())
}

fn run_git(root: &str, args: &[&str]) -> Result<String, GitOpsError> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args);
    run_with_timeout(command, GIT_TIMEOUT)
}

/// Runs `command` and returns its raw stdout, or a Spanish error.
///
/// Both pipes are drained from helper threads while the child is polled, so a
/// large diff cannot fill a pipe and deadlock the wait. On timeout the child is
/// killed and reaped before returning. Unlike the workspace inspector, an empty
/// stdout is a valid result (a file with no diff).
fn run_with_timeout(mut command: Command, timeout: Duration) -> Result<String, GitOpsError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| GitOpsError::new(format!("no se pudo ejecutar git: {error}")))?;

    let mut stdout_reader = child.stdout.take().map(spawn_reader);
    let mut stderr_reader = child.stderr.take().map(spawn_reader);

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                join_readers(&mut stdout_reader, &mut stderr_reader);
                return Err(GitOpsError::new(format!(
                    "git superó el tiempo límite de {} s",
                    timeout.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                join_readers(&mut stdout_reader, &mut stderr_reader);
                return Err(GitOpsError::new(format!("no se pudo esperar a git: {error}")));
            }
        }
    };

    let stdout = collect(stdout_reader.take());
    let stderr = collect(stderr_reader.take());

    if !status.success() {
        let message = String::from_utf8_lossy(&stderr).trim().to_owned();
        let message =
            if message.is_empty() { format!("git terminó con {status}") } else { message };
        return Err(GitOpsError::new(message));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

fn spawn_reader(mut pipe: impl Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        buffer
    })
}

fn join_readers(
    stdout: &mut Option<JoinHandle<Vec<u8>>>,
    stderr: &mut Option<JoinHandle<Vec<u8>>>,
) {
    let _ = stdout.take().map(JoinHandle::join);
    let _ = stderr.take().map(JoinHandle::join);
}

fn collect(reader: Option<JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader.map(|reader| reader.join().unwrap_or_default()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("arka-git-ops-{label}-{}-{serial}", std::process::id()))
    }

    fn git_ok(path: &Path, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(path).args(args).status().unwrap();
        assert!(status.success(), "git {args:?} falló");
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

    fn current_branch(dir: &Path) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .unwrap();
        assert!(output.status.success(), "no se pudo leer la rama actual");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[test]
    fn status_reports_modified_and_untracked_paths() {
        let dir = temp_dir("status");
        init_repo(&dir);
        fs::write(dir.join("README.md"), "hola\ncambio").unwrap();
        fs::write(dir.join("nuevo.txt"), "cambio").unwrap();

        let changes = CliGitOperations.status(dir.to_str().unwrap()).unwrap();

        let modified = changes
            .iter()
            .find(|change| change.path == "README.md")
            .expect("README.md debe aparecer");
        assert_eq!(modified.status, "modificado");
        assert!(!modified.staged);

        let untracked = changes
            .iter()
            .find(|change| change.path == "nuevo.txt")
            .expect("el archivo nuevo debe aparecer");
        assert_eq!(untracked.status, "sin seguimiento");
        assert!(!untracked.staged);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_moves_a_file_to_the_index_and_unstage_returns_it() {
        let dir = temp_dir("stage");
        init_repo(&dir);
        fs::write(dir.join("nuevo.txt"), "contenido").unwrap();
        let root = dir.to_str().unwrap();

        CliGitOperations.stage(root, "nuevo.txt").unwrap();
        let staged = CliGitOperations.status(root).unwrap();
        let entry = staged
            .iter()
            .find(|change| change.path == "nuevo.txt")
            .expect("el archivo preparado debe aparecer");
        assert!(entry.staged, "tras stage debe estar en el índice");
        assert_eq!(entry.status, "añadido");

        CliGitOperations.unstage(root, "nuevo.txt").unwrap();
        let unstaged = CliGitOperations.status(root).unwrap();
        let entry = unstaged
            .iter()
            .find(|change| change.path == "nuevo.txt")
            .expect("el archivo debe seguir ahí sin stage");
        assert!(!entry.staged, "tras unstage vuelve al árbol de trabajo");
        assert_eq!(entry.status, "sin seguimiento");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_shows_staged_and_unstaged_content() {
        let dir = temp_dir("diff");
        init_repo(&dir);
        fs::write(dir.join("README.md"), "hola\nlinea nueva").unwrap();
        let root = dir.to_str().unwrap();

        let worktree = CliGitOperations.diff(root, "README.md", false).unwrap();
        assert!(worktree.contains("+linea nueva"), "diff de trabajo inesperado: {worktree}");

        let staged_before = CliGitOperations.diff(root, "README.md", true).unwrap();
        assert!(staged_before.is_empty(), "nada preparado todavía: {staged_before:?}");

        CliGitOperations.stage(root, "README.md").unwrap();
        let staged = CliGitOperations.diff(root, "README.md", true).unwrap();
        assert!(staged.contains("+linea nueva"), "diff staged inesperado: {staged}");

        // A path without changes yields an empty diff, not an error.
        let clean = CliGitOperations.diff(root, "README.md", false).unwrap();
        assert!(clean.is_empty(), "no quedan cambios en el árbol: {clean:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_records_the_message_and_cleans_the_status() {
        let dir = temp_dir("commit");
        init_repo(&dir);
        fs::write(dir.join("nuevo.txt"), "contenido").unwrap();
        let root = dir.to_str().unwrap();
        CliGitOperations.stage(root, "nuevo.txt").unwrap();

        let output = CliGitOperations.commit(root, "feat: nuevo archivo").unwrap();
        assert!(!output.is_empty(), "git commit debe devolver su salida");
        assert!(CliGitOperations.status(root).unwrap().is_empty(), "el árbol queda limpio");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_rejects_a_blank_message() {
        let dir = temp_dir("commit-empty");
        init_repo(&dir);
        let root = dir.to_str().unwrap();

        let error = CliGitOperations.commit(root, "   ").unwrap_err();
        assert!(error.0.contains("mensaje"), "mensaje inesperado: {}", error.0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_repository_surfaces_a_git_error() {
        let dir = temp_dir("missing");
        fs::create_dir_all(&dir).unwrap();

        let error = CliGitOperations.status(dir.to_str().unwrap()).unwrap_err();
        assert!(!error.0.is_empty(), "un directorio sin repo debe explicar el fallo");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_status_splits_index_and_worktree_changes() {
        let changes = parse_status("MM src/main.rs\n?? notas.txt\nA  nuevo.txt\n");
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0].path, "src/main.rs");
        assert!(changes[0].staged);
        assert_eq!(changes[1].path, "src/main.rs");
        assert!(!changes[1].staged);
        assert_eq!(changes[2].status, "sin seguimiento");
        assert!(!changes[2].staged);
        assert_eq!(changes[3].path, "nuevo.txt");
        assert!(changes[3].staged);
        assert_eq!(changes[3].status, "añadido");
    }

    #[test]
    fn parse_status_keeps_the_new_path_of_a_rename() {
        let changes = parse_status("R  viejo.txt -> nuevo.txt\n");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "nuevo.txt");
        assert_eq!(changes[0].status, "renombrado");
        assert!(changes[0].staged);
    }

    #[test]
    fn branches_lists_local_branches_and_marks_the_current_one() {
        let dir = temp_dir("branches");
        init_repo(&dir);
        let root = dir.to_str().unwrap();
        let current = current_branch(&dir);

        let branches = CliGitOperations.branches(root).unwrap();

        let entry = branches
            .iter()
            .find(|branch| branch.name == current)
            .expect("la rama actual debe aparecer");
        assert!(entry.current, "la rama actual debe marcarse: {branches:?}");
        assert_eq!(
            branches.iter().filter(|branch| branch.current).count(),
            1,
            "solo una rama puede ser la actual: {branches:?}"
        );
        assert!(branches.iter().all(|branch| !branch.name.is_empty()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checkout_creates_a_branch_and_switches_back() {
        let dir = temp_dir("checkout");
        init_repo(&dir);
        let root = dir.to_str().unwrap();
        let original = current_branch(&dir);

        CliGitOperations.checkout(root, "feature/arka", true).unwrap();
        assert_eq!(current_branch(&dir), "feature/arka");
        let branches = CliGitOperations.branches(root).unwrap();
        assert!(
            branches.iter().any(|branch| branch.name == "feature/arka" && branch.current),
            "la rama nueva debe ser la actual: {branches:?}"
        );

        CliGitOperations.checkout(root, &original, false).unwrap();
        assert_eq!(current_branch(&dir), original);
        let branches = CliGitOperations.branches(root).unwrap();
        assert!(
            branches.iter().any(|branch| branch.name == "feature/arka" && !branch.current),
            "la rama nueva sigue existiendo: {branches:?}"
        );
        assert!(
            branches.iter().any(|branch| branch.name == original && branch.current),
            "la rama original vuelve a ser la actual: {branches:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checkout_rejects_empty_or_malformed_branch_names() {
        let dir = temp_dir("checkout-invalid");
        init_repo(&dir);
        let root = dir.to_str().unwrap();
        let original = current_branch(&dir);

        let empty = CliGitOperations.checkout(root, "   ", true).unwrap_err();
        assert!(empty.0.contains("vacío"), "mensaje inesperado: {}", empty.0);

        let spaced = CliGitOperations.checkout(root, "feat rama", true).unwrap_err();
        assert!(spaced.0.contains("espacios"), "mensaje inesperado: {}", spaced.0);

        let flag = CliGitOperations.checkout(root, "-x", true).unwrap_err();
        assert!(flag.0.contains("guion"), "mensaje inesperado: {}", flag.0);

        assert_eq!(current_branch(&dir), original, "no se debe cambiar de rama");
        assert!(
            !CliGitOperations
                .branches(root)
                .unwrap()
                .iter()
                .any(|branch| branch.name == "feat rama"),
            "no se debe crear una rama inválida"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_branches_reads_the_head_marker() {
        let branches = parse_branches("main\0*\nfeature/x\0\n");
        assert_eq!(
            branches,
            vec![
                GitBranch { name: "main".to_owned(), current: true },
                GitBranch { name: "feature/x".to_owned(), current: false },
            ]
        );
    }
}
