use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver},
        Mutex,
    },
};

use arka_application::{TerminalBackend, TerminalError, TerminalEvent, TerminalSpec};
use arka_domain::SessionId;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

/// Name of the generated bash rcfile inside the data directory.
pub const BASH_RCFILE_NAME: &str = "shell-integration.bash";

/// Name of the generated zsh `ZDOTDIR` directory inside the data directory.
pub const ZSH_DIR_NAME: &str = "shell-integration.zsh";

/// Startup file inside the generated zsh directory.
pub const ZSH_RCFILE_NAME: &str = ".zshrc";

/// Environment variable that preserves the user's original `ZDOTDIR` when Arka
/// overrides it for zsh.
pub const ORIGINAL_ZDOTDIR_ENV: &str = "ARKA_ORIGINAL_ZDOTDIR";

/// bash snippet that reports the cwd (OSC 7) and prompt/command boundaries
/// (OSC 133 A/B/C/D). Same text the UI offers to copy, kept here so the
/// infrastructure crate never depends on `arka-ui`.
const BASH_SHELL_INTEGRATION: &str = r#"# Arka Terminal · integración para bash
# Emite OSC 7 (directorio actual) y OSC 133 (inicio/fin de prompt y comando).
__arka_prompt() {
  local status=$?
  printf '\033]133;D;exit=%s\033\\' "$status"
  printf '\033]7;file://%s%s\033\\' "${HOSTNAME:-localhost}" "$PWD"
  printf '\033]133;A\033\\\033]133;B\033\\'
}
case "${PROMPT_COMMAND:-}" in
  *__arka_prompt*) ;;
  *) PROMPT_COMMAND="__arka_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}" ;;
esac
PS0='\033]133;C\033\\'
"#;

/// zsh snippet that reports the cwd (OSC 7) and prompt/command boundaries
/// (OSC 133 A/B/C/D).
const ZSH_SHELL_INTEGRATION: &str = r#"# Arka Terminal · integración para zsh
# Emite OSC 7 (directorio actual) y OSC 133 (inicio/fin de prompt y comando).
__arka_precmd() {
  local status=$?
  printf '\033]133;D;exit=%s\033\\' "$status"
  printf '\033]7;file://%s%s\033\\' "${HOST:-localhost}" "$PWD"
  printf '\033]133;A\033\\\033]133;B\033\\'
}
__arka_preexec() {
  printf '\033]133;C\033\\'
}
autoload -Uz add-zsh-hook
add-zsh-hook precmd __arka_precmd
add-zsh-hook preexec __arka_preexec
"#;

/// Generated startup files for opt-in local shell integration.
///
/// Every file lives under the data directory; Arka never edits the user's
/// dotfiles. Only bash and zsh are supported, and only for local terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellIntegration {
    /// Target of `bash --rcfile`; it sources `~/.bashrc` first.
    pub bash_rcfile: PathBuf,
    /// Directory assigned to `ZDOTDIR` for zsh; it contains a `.zshrc` that
    /// sources the user's own rcfile and then the snippet.
    pub zsh_dir: PathBuf,
}

impl ShellIntegration {
    /// Writes the generated startup files with `0600` permissions.
    ///
    /// It is idempotent: the files are rewritten on every startup so an upgrade
    /// always ships the current snippet.
    pub fn install(data_dir: &Path) -> std::io::Result<Self> {
        let bash_rcfile = data_dir.join(BASH_RCFILE_NAME);
        write_private(&bash_rcfile, &bash_rcfile_contents())?;
        let zsh_dir = data_dir.join(ZSH_DIR_NAME);
        std::fs::create_dir_all(&zsh_dir)?;
        write_private(&zsh_dir.join(ZSH_RCFILE_NAME), &zsh_rcfile_contents())?;
        Ok(Self { bash_rcfile, zsh_dir })
    }
}

/// Options of [`LocalPtyBackend`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalTerminalOptions {
    /// Generated startup files when `shell_integration: "auto"` is enabled.
    /// `None` keeps the shell exactly as before.
    pub shell_integration: Option<ShellIntegration>,
}

/// Shell family detected from the executable name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellFamily {
    Bash,
    Zsh,
    Other,
}

fn shell_family(shell: &str) -> ShellFamily {
    let name = Path::new(shell).file_name().and_then(std::ffi::OsStr::to_str).unwrap_or(shell);
    match name {
        "bash" => ShellFamily::Bash,
        "zsh" => ShellFamily::Zsh,
        _ => ShellFamily::Other,
    }
}

/// Program, arguments and extra environment for a local shell.
///
/// Pure so the integration wiring can be tested without spawning a PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Builds the command for a local shell.
///
/// With `integration` set, bash gets `--rcfile <generated>` and zsh gets
/// `ZDOTDIR=<generated>` plus `ARKA_ORIGINAL_ZDOTDIR` when the process already
/// had one. Other shells and `None` keep the historical behavior: the plain
/// executable, no arguments and no extra environment.
#[must_use]
pub fn shell_command(
    shell: &str,
    integration: Option<&ShellIntegration>,
    original_zdotdir: Option<&str>,
) -> ShellCommand {
    let mut command = ShellCommand { program: shell.to_owned(), args: Vec::new(), env: Vec::new() };
    let Some(integration) = integration else {
        return command;
    };
    match shell_family(shell) {
        ShellFamily::Bash => {
            command.args.push("--rcfile".to_owned());
            command.args.push(integration.bash_rcfile.to_string_lossy().into_owned());
        }
        ShellFamily::Zsh => {
            command
                .env
                .push(("ZDOTDIR".to_owned(), integration.zsh_dir.to_string_lossy().into_owned()));
            if let Some(original) = original_zdotdir {
                command.env.push((ORIGINAL_ZDOTDIR_ENV.to_owned(), original.to_owned()));
            }
        }
        ShellFamily::Other => {}
    }
    command
}

fn bash_rcfile_contents() -> String {
    format!(
        "# Arka Terminal · arranque para bash con integración automática.\n\
         # Generado por Arka; se reescribe al arrancar. No lo edites.\n\
         # `bash --rcfile` sustituye al rc de login solo en esta sesión.\n\
         if [ -f \"$HOME/.bashrc\" ]; then\n  . \"$HOME/.bashrc\"\nfi\n\n\
         {BASH_SHELL_INTEGRATION}"
    )
}

fn zsh_rcfile_contents() -> String {
    format!(
        "# Arka Terminal · arranque para zsh con integración automática.\n\
         # Generado por Arka; se reescribe al arrancar. No lo edites.\n\
         # Arka apunta ZDOTDIR a este directorio y guarda el original en\n\
         # ARKA_ORIGINAL_ZDOTDIR para poder cargar tu configuración.\n\
         if [ -n \"${{ARKA_ORIGINAL_ZDOTDIR:-}}\" ] && \
         [ -f \"$ARKA_ORIGINAL_ZDOTDIR/.zshrc\" ]; then\n  \
         . \"$ARKA_ORIGINAL_ZDOTDIR/.zshrc\"\n\
         elif [ -f \"$HOME/.zshrc\" ]; then\n  . \"$HOME/.zshrc\"\nfi\n\n\
         {ZSH_SHELL_INTEGRATION}"
    )
}

/// Writes `contents` to `path` with `0600` on Unix, tightening an existing file.
fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

struct LocalSession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send>,
}

/// Local shell adapter backed by a real PTY (`portable-pty`).
///
/// This is what makes Arka usable as a local terminal, not only as an SSH
/// client: `htop`, `vim`, TUIs and interactive prompts all work.
pub struct LocalPtyBackend {
    sessions: Mutex<HashMap<SessionId, LocalSession>>,
    shell_integration: Option<ShellIntegration>,
}

impl Default for LocalPtyBackend {
    fn default() -> Self {
        Self::with_options(LocalTerminalOptions::default())
    }
}

impl LocalPtyBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the backend with optional generated startup files.
    ///
    /// Default options keep the historical behavior: the shell starts from the
    /// user's own rc files and Arka writes nothing.
    #[must_use]
    pub fn with_options(options: LocalTerminalOptions) -> Self {
        Self { sessions: Mutex::new(HashMap::new()), shell_integration: options.shell_integration }
    }

    fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<SessionId, LocalSession>>, TerminalError> {
        self.sessions.lock().map_err(|_| TerminalError::new("registro de PTYs bloqueado"))
    }

    /// Number of live PTY sessions.
    ///
    /// Hidden from the docs and intended for leak/soak tests (ARK-907); it is
    /// not part of the terminal API the rest of the app consumes.
    #[doc(hidden)]
    #[must_use]
    pub fn session_count(&self) -> usize {
        self.sessions.lock().map_or(0, |sessions| sessions.len())
    }
}

impl TerminalBackend for LocalPtyBackend {
    fn open(
        &self,
        session_id: SessionId,
        spec: TerminalSpec,
    ) -> Result<Receiver<TerminalEvent>, TerminalError> {
        let TerminalSpec::Local { shell, cwd, cols, rows } = spec else {
            return Err(TerminalError::new("LocalPtyBackend solo acepta TerminalSpec::Local"));
        };

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalError::new(error.to_string()))?;

        let mut command = {
            let original_zdotdir = std::env::var("ZDOTDIR").ok();
            let spec =
                shell_command(&shell, self.shell_integration.as_ref(), original_zdotdir.as_deref());
            let mut command = CommandBuilder::new(&spec.program);
            for arg in &spec.args {
                command.arg(arg);
            }
            for (key, value) in &spec.env {
                command.env(key, value);
            }
            command
        };
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        if let Some(cwd) = cwd {
            command.cwd(cwd);
        }

        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| TerminalError::new(error.to_string()))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| TerminalError::new(error.to_string()))?;
        let writer =
            pair.master.take_writer().map_err(|error| TerminalError::new(error.to_string()))?;

        let (events_tx, events_rx) = mpsc::channel();
        let _ = events_tx.send(TerminalEvent::Connected);

        let reader_tx = events_tx.clone();
        std::thread::Builder::new()
            .name(format!("arka-pty-{session_id}"))
            .spawn(move || {
                let mut buffer = [0u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            if reader_tx.send(TerminalEvent::Data(buffer[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = reader_tx.send(TerminalEvent::Error(error.to_string()));
                            break;
                        }
                    }
                }
                let _ = reader_tx.send(TerminalEvent::Disconnected {
                    reason: Some("el shell local terminó".into()),
                });
            })
            .map_err(|error| TerminalError::new(error.to_string()))?;

        self.lock()?.insert(session_id, LocalSession { master: pair.master, writer, child });

        Ok(events_rx)
    }

    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError> {
        let mut sessions = self.lock()?;
        let session =
            sessions.get_mut(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        session.writer.write_all(data).map_err(|error| TerminalError::new(error.to_string()))?;
        session.writer.flush().map_err(|error| TerminalError::new(error.to_string()))?;
        Ok(())
    }

    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let sessions = self.lock()?;
        let session =
            sessions.get(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        session
            .master
            .resize(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalError::new(error.to_string()))?;
        Ok(())
    }

    fn close(&self, session_id: SessionId) -> Result<(), TerminalError> {
        let mut sessions = self.lock()?;
        let mut session =
            sessions.remove(&session_id).ok_or_else(|| TerminalError::not_found(session_id))?;
        let _ = session.child.kill();
        Ok(())
    }
}

impl Drop for LocalPtyBackend {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.sessions.lock() {
            for (_, mut session) in sessions.drain() {
                let _ = session.child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn spec() -> TerminalSpec {
        TerminalSpec::Local {
            shell: "/bin/sh".into(),
            cwd: std::env::current_dir().ok(),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn opens_a_shell_and_echoes_output() {
        let backend = LocalPtyBackend::new();
        let session = SessionId::new();
        let events = backend.open(session, spec()).unwrap();

        // The first event is Connected.
        match events.recv_timeout(Duration::from_secs(5)) {
            Ok(TerminalEvent::Connected) => {}
            other => panic!("expected Connected, got {other:?}"),
        }

        backend.write(session, b"echo arka-pty\n").unwrap();
        let mut output = Vec::new();
        while let Ok(event) = events.recv_timeout(Duration::from_secs(5)) {
            if let TerminalEvent::Data(data) = event {
                output.extend_from_slice(&data);
                if String::from_utf8_lossy(&output).contains("arka-pty") {
                    break;
                }
            }
        }
        assert!(
            String::from_utf8_lossy(&output).contains("arka-pty"),
            "no output received: {output:?}"
        );

        backend.close(session).unwrap();
    }

    #[test]
    fn rejects_remote_specs() {
        let backend = LocalPtyBackend::new();
        let result = backend.open(
            SessionId::new(),
            TerminalSpec::Remote {
                host_id: arka_domain::HostId::new(),
                hostname: "example.com".into(),
                port: 22,
                username: "me".into(),
                auth: arka_application::RemoteAuth::Agent,
                cols: 80,
                rows: 24,
            },
        );
        assert!(result.is_err());
    }

    fn temp_data_dir(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("arka-shell-int-{label}-{}-{serial}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_writes_private_startup_files_under_the_data_dir() {
        let dir = temp_data_dir("install");

        let integration = ShellIntegration::install(&dir).unwrap();

        assert_eq!(integration.bash_rcfile, dir.join(BASH_RCFILE_NAME));
        assert_eq!(integration.zsh_dir, dir.join(ZSH_DIR_NAME));
        assert!(integration.bash_rcfile.is_file());
        assert!(integration.zsh_dir.join(ZSH_RCFILE_NAME).is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                std::fs::metadata(&integration.bash_rcfile).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "el rcfile generado debe ser privado");
            let zsh_mode = std::fs::metadata(integration.zsh_dir.join(ZSH_RCFILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(zsh_mode, 0o600, "el .zshrc generado debe ser privado");
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bash_startup_sources_the_user_rc_and_emits_osc7_and_osc133() {
        let contents = bash_rcfile_contents();

        assert!(contents.contains(". \"$HOME/.bashrc\""), "debe cargar el rc del usuario");
        assert!(contents.contains("[ -f \"$HOME/.bashrc\" ]"), "solo si el rc existe");
        for marker in ["133;A", "133;B", "133;C", "133;D;exit="] {
            assert!(contents.contains(marker), "falta {marker}");
        }
        assert!(contents.contains("7;file://"), "falta OSC 7");
        assert!(contents.contains("\"$PWD\""), "el cwd debe ir entrecomillado");
        assert!(!contents.contains("eval"), "no debe evaluar texto dinámico");
    }

    #[test]
    fn zsh_startup_sources_the_original_zdotdir_or_home_and_emits_osc() {
        let contents = zsh_rcfile_contents();

        assert!(
            contents.contains(". \"$ARKA_ORIGINAL_ZDOTDIR/.zshrc\""),
            "debe respetar el ZDOTDIR original"
        );
        assert!(contents.contains(". \"$HOME/.zshrc\""), "respaldo con ~/.zshrc");
        for marker in ["133;A", "133;B", "133;C", "133;D;exit="] {
            assert!(contents.contains(marker), "falta {marker}");
        }
        assert!(contents.contains("7;file://"), "falta OSC 7");
        assert!(contents.contains("\"$PWD\""), "el cwd debe ir entrecomillado");
        assert!(!contents.contains("eval"), "no debe evaluar texto dinámico");
    }

    #[test]
    fn shell_command_is_unchanged_without_integration() {
        for shell in ["/bin/bash", "/usr/bin/zsh", "/usr/bin/fish"] {
            let command = shell_command(shell, None, Some("/home/me/.config/zsh"));

            assert_eq!(command.program, shell);
            assert!(command.args.is_empty(), "{shell} no debe recibir argumentos");
            assert!(command.env.is_empty(), "{shell} no debe recibir entorno extra");
        }

        let backend = LocalPtyBackend::new();
        assert!(backend.shell_integration.is_none(), "sin opciones no se genera nada");
    }

    #[test]
    fn shell_command_wires_bash_rcfile() {
        let dir = temp_data_dir("bash");
        let integration = ShellIntegration::install(&dir).unwrap();

        let command = shell_command("/usr/bin/bash", Some(&integration), None);

        assert_eq!(command.program, "/usr/bin/bash");
        assert_eq!(
            command.args,
            vec!["--rcfile".to_owned(), integration.bash_rcfile.to_string_lossy().into_owned()]
        );
        assert!(command.env.is_empty(), "bash no necesita variables extra");

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shell_command_wires_zsh_zdotdir_and_preserves_the_original() {
        let dir = temp_data_dir("zsh");
        let integration = ShellIntegration::install(&dir).unwrap();

        let command = shell_command("/usr/bin/zsh", Some(&integration), None);
        assert_eq!(command.program, "/usr/bin/zsh");
        assert!(command.args.is_empty());
        assert_eq!(
            command.env,
            vec![("ZDOTDIR".to_owned(), integration.zsh_dir.to_string_lossy().into_owned())]
        );

        let command =
            shell_command("/usr/bin/zsh", Some(&integration), Some("/home/me/.config/zsh"));
        assert!(command
            .env
            .contains(&(ORIGINAL_ZDOTDIR_ENV.to_owned(), "/home/me/.config/zsh".to_owned())));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shell_command_ignores_shells_without_integration_support() {
        let dir = temp_data_dir("fish");
        let integration = ShellIntegration::install(&dir).unwrap();

        let command = shell_command("/usr/bin/fish", Some(&integration), Some("/tmp"));

        assert_eq!(command.program, "/usr/bin/fish");
        assert!(command.args.is_empty(), "fish conserva el comportamiento actual");
        assert!(command.env.is_empty(), "fish conserva el comportamiento actual");

        std::fs::remove_dir_all(dir).unwrap();
    }
}
