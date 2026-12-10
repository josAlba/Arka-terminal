use std::{
    collections::HashMap,
    io::Read,
    process::{Command, Stdio},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use arka_application::{
    GitBranch, GitFileChange, GitOperations, GitOpsError, GitSubmodule, GitWorktree,
};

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

    fn worktrees(&self, root: &str) -> Result<Vec<GitWorktree>, GitOpsError> {
        let output = run_git(root, &["worktree", "list", "--porcelain"])?;
        Ok(parse_worktrees(&output))
    }

    fn add_worktree(
        &self,
        root: &str,
        path: &str,
        branch: Option<&str>,
        create_branch: bool,
    ) -> Result<(), GitOpsError> {
        validate_path_argument(path, "la ruta del worktree")?;
        if create_branch {
            let branch = branch
                .ok_or_else(|| GitOpsError::new("hay que indicar la rama del worktree nuevo"))?;
            validate_branch_name(branch)?;
            // `git worktree add -b <branch> <path>`
            return run_git(root, &["worktree", "add", "-b", branch, path]).map(|_| ());
        }
        if let Some(branch) = branch {
            validate_branch_name(branch)?;
            // `git worktree add <path> <branch>`
            return run_git(root, &["worktree", "add", path, branch]).map(|_| ());
        }
        // `git worktree add <path>` (detached HEAD at the current commit).
        run_git(root, &["worktree", "add", path]).map(|_| ())
    }

    fn remove_worktree(&self, root: &str, path: &str, force: bool) -> Result<(), GitOpsError> {
        validate_path_argument(path, "la ruta del worktree")?;
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(path);
        run_git(root, &args).map(|_| ())
    }

    fn submodules(&self, root: &str) -> Result<Vec<GitSubmodule>, GitOpsError> {
        let output = run_git(root, &["submodule", "status", "--recursive"])?;
        let mut submodules = parse_submodule_status(&output);
        if submodules.is_empty() {
            return Ok(submodules);
        }
        // `status` knows the path and commit but not the URL, which lives in
        // `.gitmodules`. A missing or unreadable file leaves the URL empty
        // instead of failing the whole listing.
        let urls = run_git(
            root,
            &["config", "--file", ".gitmodules", "--get-regexp", r"^submodule\..*\.(path|url)$"],
        )
        .map(|output| parse_gitmodules_urls(&output))
        .unwrap_or_default();
        for submodule in &mut submodules {
            if let Some(url) = urls.get(&submodule.path) {
                submodule.url.clone_from(url);
            }
        }
        Ok(submodules)
    }

    fn update_submodules(
        &self,
        root: &str,
        init: bool,
        recursive: bool,
    ) -> Result<(), GitOpsError> {
        let mut args = vec!["submodule", "update"];
        if init {
            args.push("--init");
        }
        if recursive {
            args.push("--recursive");
        }
        run_git(root, &args).map(|_| ())
    }
}

/// Escapes nothing: rejects a path that cannot be a single literal `git`
/// argument. Paths with spaces are fine because the adapter passes them as one
/// argument; a leading `-` would be read as an option and NUL cannot reach a
/// process argument.
fn validate_path_argument(path: &str, label: &str) -> Result<(), GitOpsError> {
    if path.trim().is_empty() {
        return Err(GitOpsError::new(format!("{label} no puede estar vacía")));
    }
    if path.contains('\0') {
        return Err(GitOpsError::new(format!("{label} no puede contener bytes nulos")));
    }
    if path.starts_with('-') {
        return Err(GitOpsError::new(format!("{label} no puede empezar por guion")));
    }
    Ok(())
}

/// Parses `git worktree list --porcelain`.
///
/// `git` emits a blank line between worktrees and always lists the main
/// worktree first, so the first parsed entry is flagged as `is_main`. A branch
/// line holds a full `refs/heads/...` ref; `detached` worktrees get `None`.
fn parse_worktrees(output: &str) -> Vec<GitWorktree> {
    let mut worktrees: Vec<GitWorktree> = Vec::new();
    let mut current: Option<GitWorktree> = None;

    for line in output.lines() {
        if line.trim().is_empty() {
            if let Some(worktree) = current.take() {
                worktrees.push(worktree);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(worktree) = current.take() {
                worktrees.push(worktree);
            }
            current = Some(GitWorktree {
                path: path.trim().to_owned(),
                branch: None,
                head: None,
                is_main: false,
            });
        } else if let Some(head) = line.strip_prefix("HEAD ") {
            if let Some(worktree) = current.as_mut() {
                worktree.head = Some(head.trim().to_owned());
            }
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if let Some(worktree) = current.as_mut() {
                let branch = branch.trim();
                worktree.branch =
                    Some(branch.strip_prefix("refs/heads/").unwrap_or(branch).to_owned());
            }
        }
    }
    if let Some(worktree) = current.take() {
        worktrees.push(worktree);
    }
    if let Some(main) = worktrees.first_mut() {
        main.is_main = true;
    }
    worktrees
}

/// Parses `git submodule status --recursive`.
///
/// Each line is `<marker><commit> <path>[ (<describe>)]`; the marker is `-`
/// for an uninitialized submodule, `+` for a checkout that differs from the
/// index and a space (or `U`) for a clean one.
fn parse_submodule_status(output: &str) -> Vec<GitSubmodule> {
    output
        .lines()
        .filter_map(|line| {
            let mut chars = line.chars();
            let marker = chars.next()?;
            if !matches!(marker, ' ' | '-' | '+' | 'U') {
                return None;
            }
            let (commit, remainder) = chars.as_str().split_once(' ')?;
            let path = remainder.split(" (").next()?.trim();
            if path.is_empty() {
                return None;
            }
            Some(GitSubmodule {
                path: path.to_owned(),
                url: String::new(),
                commit: commit.to_owned(),
                initialized: marker != '-',
            })
        })
        .collect()
}

/// Parses `git config --file .gitmodules --get-regexp` output into a
/// `path -> url` map.
///
/// Lines look like `submodule.<name>.path <path>` and
/// `submodule.<name>.url <url>`; the section name pairs both values even when
/// it contains dots.
fn parse_gitmodules_urls(output: &str) -> HashMap<String, String> {
    let mut entries: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("submodule.") else {
            continue;
        };
        if let Some(name) = rest.strip_suffix(".path") {
            entries.entry(name.to_owned()).or_default().0 = Some(value.trim().to_owned());
        } else if let Some(name) = rest.strip_suffix(".url") {
            entries.entry(name.to_owned()).or_default().1 = Some(value.trim().to_owned());
        }
    }
    entries.into_values().filter_map(|(path, url)| Some((path?, url?))).collect()
}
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
    fn worktrees_lists_the_main_worktree() {
        let dir = temp_dir("worktree-list");
        init_repo(&dir);
        let root = dir.to_str().unwrap();

        let worktrees = CliGitOperations.worktrees(root).unwrap();

        assert_eq!(worktrees.len(), 1, "un repo recién creado tiene un worktree: {worktrees:?}");
        let main = &worktrees[0];
        assert!(main.is_main, "el primer worktree es el principal: {main:?}");
        assert_eq!(
            Path::new(&main.path),
            fs::canonicalize(&dir).unwrap(),
            "la ruta del worktree principal debe coincidir"
        );
        assert_eq!(main.branch.as_deref(), Some(current_branch(&dir).as_str()));
        assert!(
            main.head.as_deref().is_some_and(|head| head.len() >= 7),
            "el HEAD debe ser un objeto git: {main:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_and_remove_worktree_roundtrip() {
        let dir = temp_dir("worktree-add");
        init_repo(&dir);
        let root = dir.to_str().unwrap();
        let linked = temp_dir("worktree-linked");
        let linked_path = linked.to_str().unwrap().to_owned();

        CliGitOperations.add_worktree(root, &linked_path, Some("feature/wt"), true).unwrap();

        let worktrees = CliGitOperations.worktrees(root).unwrap();
        assert_eq!(worktrees.len(), 2, "debe aparecer el worktree nuevo: {worktrees:?}");
        let added = worktrees
            .iter()
            .find(|worktree| Path::new(&worktree.path) == fs::canonicalize(&linked).unwrap())
            .expect("el worktree nuevo debe estar en la lista");
        assert!(!added.is_main, "el worktree nuevo no es el principal");
        assert_eq!(added.branch.as_deref(), Some("feature/wt"));

        CliGitOperations.remove_worktree(root, &linked_path, false).unwrap();

        let remaining = CliGitOperations.worktrees(root).unwrap();
        assert_eq!(remaining.len(), 1, "el worktree eliminado debe desaparecer: {remaining:?}");
        assert!(remaining[0].is_main);
        assert!(!linked.exists(), "git debe borrar la ruta del worktree");

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&linked);
    }

    #[test]
    fn add_worktree_rejects_an_empty_path_without_touching_git() {
        let dir = temp_dir("worktree-invalid");
        init_repo(&dir);
        let root = dir.to_str().unwrap();

        let error = CliGitOperations.add_worktree(root, "  ", None, false).unwrap_err();
        assert!(error.0.contains("vacía"), "mensaje inesperado: {}", error.0);

        let nul = CliGitOperations.add_worktree(root, "/tmp/a\0b", None, false).unwrap_err();
        assert!(nul.0.contains("nulos"), "mensaje inesperado: {}", nul.0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_worktrees_flags_the_first_entry_and_strips_the_ref_prefix() {
        let output = "worktree /repo\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\nworktree /repo-wt\nHEAD 2222222222222222222222222222222222222222\ndetached\n";

        let worktrees = parse_worktrees(output);

        assert_eq!(worktrees.len(), 2);
        assert!(worktrees[0].is_main);
        assert_eq!(worktrees[0].path, "/repo");
        assert_eq!(worktrees[0].branch.as_deref(), Some("main"));
        assert_eq!(worktrees[0].head.as_deref(), Some("1111111111111111111111111111111111111111"));
        assert!(!worktrees[1].is_main);
        assert_eq!(worktrees[1].path, "/repo-wt");
        assert_eq!(worktrees[1].branch, None, "un worktree detached no tiene rama");
        assert_eq!(worktrees[1].head.as_deref(), Some("2222222222222222222222222222222222222222"));
    }

    #[test]
    fn parse_submodule_status_reads_markers_paths_and_commits() {
        let output = concat!(
            "-1111111111111111111111111111111111111111 vendor/sin-init\n",
            "+2222222222222222222222222222222222222222 vendor/cambiado (heads/main)\n",
            " 3333333333333333333333333333333333333333 vendor/limpio\n",
        );

        let submodules = parse_submodule_status(output);

        assert_eq!(submodules.len(), 3, "se esperaban tres submodules: {submodules:?}");
        assert!(!submodules[0].initialized, "el marcador - no está inicializado");
        assert_eq!(submodules[0].path, "vendor/sin-init");
        assert_eq!(submodules[0].commit, "1111111111111111111111111111111111111111");
        assert!(submodules[1].initialized, "el marcador + está inicializado");
        assert_eq!(submodules[1].path, "vendor/cambiado");
        assert_eq!(submodules[1].commit, "2222222222222222222222222222222222222222");
        assert!(submodules[2].initialized, "el marcador espacio está limpio");
        assert_eq!(submodules[2].path, "vendor/limpio");
    }

    #[test]
    fn parse_gitmodules_urls_pairs_path_and_url_by_name() {
        let output = "submodule.vendor/lib.path vendor/lib\n\
                      submodule.vendor/lib.url https://example.com/lib.git\n\
                      submodule.otro.path otro\n\
                      submodule.otro.url ../otro.git\n";

        let urls = parse_gitmodules_urls(output);

        assert_eq!(urls.get("vendor/lib").map(String::as_str), Some("https://example.com/lib.git"));
        assert_eq!(urls.get("otro").map(String::as_str), Some("../otro.git"));
    }

    #[test]
    fn submodules_lists_a_gitlink_and_reads_its_url() {
        let origin = temp_dir("submodule-origin");
        init_repo(&origin);
        let commit = String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(&origin)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let dir = temp_dir("submodule-main");
        init_repo(&dir);
        let origin_path = origin.to_str().unwrap();
        fs::write(
            dir.join(".gitmodules"),
            format!("[submodule \"vendor/lib\"]\n\tpath = vendor/lib\n\turl = {origin_path}\n"),
        )
        .unwrap();
        // A gitlink needs no clone, so the test never uses the `file` transport.
        git_ok(
            &dir,
            &["update-index", "--add", "--cacheinfo", &format!("160000,{commit},vendor/lib")],
        );
        git_ok(&dir, &["add", ".gitmodules"]);
        git_ok(&dir, &["commit", "-qm", "add gitlink"]);
        let root = dir.to_str().unwrap();

        let submodules = CliGitOperations.submodules(root).unwrap();
        assert_eq!(submodules.len(), 1, "debe listarse el submodule: {submodules:?}");
        assert_eq!(submodules[0].path, "vendor/lib");
        assert_eq!(submodules[0].url, origin_path);
        assert!(!submodules[0].initialized, "un gitlink sin .git/modules no está inicializado");
        assert_eq!(submodules[0].commit, commit);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&origin);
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
