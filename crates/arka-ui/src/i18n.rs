//! Minimal Spanish/English UI translation (ARK-409).
//!
//! Spanish is the source language: every UI string is written in Spanish and
//! passed through [`t`]. When the user selects English, [`t`] looks the string
//! up in the static dictionary and falls back to Spanish for any key that has
//! not been translated yet. No allocation happens for Spanish, and the current
//! language is a single process-wide value because there is exactly one UI.

use std::sync::atomic::{AtomicU8, Ordering};

/// UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    /// Spanish (source language).
    #[default]
    Es,
    /// English translation.
    En,
}

impl Lang {
    /// Every language offered by the selector.
    pub const ALL: [Self; 2] = [Self::Es, Self::En];

    /// Stable identifier stored in `ui-settings.conf`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Es => "es",
            Self::En => "en",
        }
    }

    /// Label shown in the selector, in its own language.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Es => "Español",
            Self::En => "English",
        }
    }

    /// Parses a persisted identifier. Unknown values return `None` so the
    /// previous language is kept instead of failing to start.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "es" | "esp" | "espanol" | "español" | "spanish" => Some(Self::Es),
            "en" | "eng" | "english" | "ingles" | "inglés" => Some(Self::En),
            _ => None,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Sets the process-wide UI language.
pub fn set_lang(lang: Lang) {
    CURRENT.store(
        match lang {
            Lang::Es => 0,
            Lang::En => 1,
        },
        Ordering::Relaxed,
    );
}

/// Returns the current UI language.
#[must_use]
pub fn lang() -> Lang {
    if CURRENT.load(Ordering::Relaxed) == 1 {
        Lang::En
    } else {
        Lang::Es
    }
}

/// Translates a Spanish UI string into the current language.
///
/// The argument must be a `'static` literal so Spanish needs no allocation and
/// every key can be checked against the dictionary.
#[must_use]
pub fn t(key: &'static str) -> &'static str {
    translate(lang(), key)
}

/// Translates a Spanish UI string into `lang`, falling back to Spanish.
#[must_use]
pub fn translate(lang: Lang, key: &'static str) -> &'static str {
    match lang {
        Lang::Es => key,
        Lang::En => EN
            .iter()
            .find_map(|(source, target)| (*source == key).then_some(*target))
            .unwrap_or(key),
    }
}

/// English dictionary. Spanish keys are the fallback, so a missing entry is a
/// visible but harmless gap.
static EN: &[(&str, &str)] = &[
    ("Ajustes", "Settings"),
    ("Apariencia", "Appearance"),
    ("Archivos", "Files"),
    ("Buscar", "Search"),
    ("Buscar actualizaciones…", "Check for updates…"),
    ("Cerrar", "Close"),
    ("Conectar", "Connect"),
    ("Configuración de apariencia", "Appearance settings"),
    ("Copiar", "Copy"),
    ("Dashboard de hosts", "Host dashboard"),
    ("Dictado por voz", "Voice dictation"),
    ("Editar perfil", "Edit profile"),
    ("Eliminar", "Delete"),
    ("Eliminar perfil", "Delete profile"),
    ("Enviar", "Send"),
    ("Exportar", "Export"),
    ("Guardar", "Save"),
    ("HOSTS", "HOSTS"),
    ("Importar", "Import"),
    ("LATENCIA (ida y vuelta)", "LATENCY (round trip)"),
    ("MÉTRICAS", "METRICS"),
    ("Nueva pestaña local", "New local tab"),
    ("Nueva pestaña tmux", "New tmux tab"),
    ("Nuevo perfil", "New profile"),
    ("Reenvíos", "Port forwards"),
    ("Refrescar", "Refresh"),
    ("Snippets", "Snippets"),
    ("Terminal local", "Local terminal"),
    ("tmux", "tmux"),
    ("Sin grupo", "No group"),
    ("Seleccionar", "Select"),
    ("Cancelar", "Cancel"),
    ("Reintentar", "Retry"),
    ("Detener", "Stop"),
    ("Iniciar", "Start"),
    ("Subir", "Up"),
    ("Enviar a", "Send to"),
    ("Adjuntar", "Attach"),
    ("Broadcast", "Broadcast"),
    ("Comandos", "Commands"),
    ("Perfil", "Profile"),
    ("Sesión", "Session"),
    ("Historial", "History"),
    ("Procesos", "Processes"),
    ("RED", "NETWORK"),
    ("DISCO", "DISK"),
    ("NÚCLEOS", "CORES"),
    ("GPU", "GPU"),
    ("COPIA", "COPY"),
    ("LOCAL", "LOCAL"),
    ("SSH", "SSH"),
    ("shell local con PTY", "local shell with PTY"),
    ("shell local", "local shell"),
    ("control mode", "control mode"),
    ("sin datos", "no data"),
    ("sin cambios", "no changes"),
    ("inicializado", "initialized"),
    ("pendiente", "pending"),
    ("principal", "main"),
    ("inactiva", "inactive"),
    ("conectada", "connected"),
    ("reconectando", "reconnecting"),
    ("cerrada", "closed"),
    ("error", "error"),
    ("Error", "Error"),
    ("Aviso", "Warning"),
    ("Cancelar selección", "Cancel selection"),
    ("Añadir host", "Add host"),
    ("Añadir tu primer host", "Add your first host"),
    ("Importar ~/.ssh/config", "Import ~/.ssh/config"),
    ("Conexión rápida", "Quick connect"),
    ("Conexión rápida…", "Quick connect…"),
    ("Abrir terminal local", "Open local terminal"),
    ("Abrir", "Open"),
    ("Abrir editor", "Open editor"),
    ("Abrir cambios", "Open changes"),
    ("Cambios", "Changes"),
    ("Worktrees", "Worktrees"),
    ("Submodules", "Submodules"),
    ("Commit", "Commit"),
    ("Rama", "Branch"),
    ("Crear y cambiar", "Create and switch"),
    ("Cambiar", "Switch"),
    ("Mensaje de commit", "Commit message"),
    ("Stage", "Stage"),
    ("Unstage", "Unstage"),
    ("Nueva carpeta", "New folder"),
    ("Renombrar", "Rename"),
    ("Descargar", "Download"),
    ("Actualizar", "Refresh"),
    ("Añadir", "Add"),
    ("Borrar", "Delete"),
    ("Guardar perfil", "Save profile"),
    ("Repetir onboarding", "Repeat onboarding"),
    ("Sincronizar perfil…", "Sync profile…"),
    ("Exportar perfil", "Export profile"),
    ("Importar perfil", "Import profile"),
    ("Passphrase", "Passphrase"),
    ("Archivo", "File"),
    ("Recortar cuadrado", "Crop to square"),
    ("Quitar avatar", "Remove avatar"),
    (
        "Permitir Gravatar (envía el hash MD5 del email)",
        "Allow Gravatar (sends the email MD5 hash)",
    ),
    ("Solo ejecución (sin shell)", "Exec-only (no shell)"),
    ("Bastión (ProxyJump)", "Bastion (ProxyJump)"),
    ("Ninguno", "None"),
    ("Alertas de métricas", "Metrics alerts"),
    ("Claves conocidas en known_hosts", "Known keys in known_hosts"),
    ("Usar terminal real", "Use real terminal"),
    ("Ver más", "Show more"),
    ("Ver menos", "Show less"),
    ("Reejecutar", "Run again"),
    ("¿Seguro?", "Sure?"),
    ("Exportar métricas", "Export metrics"),
    ("Integración de shell", "Shell integration"),
    ("Render enriquecido", "Rich rendering"),
    ("Mayúsculas", "Case sensitive"),
    ("Anterior", "Previous"),
    ("Siguiente", "Next"),
    ("Limpiar", "Clear"),
    ("sin resultados", "no results"),
    ("Cargar anteriores", "Load older"),
    ("Tú", "You"),
    ("Sistema", "System"),
    ("Terminal", "Terminal"),
    ("Ya estás en la última versión", "You are on the latest version"),
    ("Descargar actualización", "Download update"),
    ("Actualizaciones", "Updates"),
    ("Buscar actualizaciones", "Check for updates"),
    ("Dashboard", "Dashboard"),
    ("Reenvíos de puertos", "Port forwards"),
    ("Reglas activas", "Active rules"),
    ("Nueva regla", "New rule"),
    ("Puerto local", "Local port"),
    ("Puerto destino", "Target port"),
    ("Host destino", "Target host"),
    ("Remoto (-R)", "Remote (-R)"),
    ("Local (-L)", "Local (-L)"),
    ("Perfil activo cambiado.", "Active profile changed."),
    ("Perfil creado.", "Profile created."),
    ("Perfil eliminado.", "Profile deleted."),
    ("Perfil actualizado.", "Profile updated."),
    ("Apariencia actualizada.", "Appearance updated."),
    ("Conversación exportada", "Conversation exported"),
    ("Métricas exportadas al portapapeles", "Metrics copied to the clipboard"),
    ("Dictado insertado en el composer.", "Dictation inserted into the composer."),
    ("Escuchando…", "Listening…"),
    ("+ Añadir", "+ Add"),
    ("+ Host", "+ Host"),
    ("Abre al menos una pestaña para usar broadcast.", "Open at least one tab to use broadcast."),
    ("Abre el repo con $VISUAL, $EDITOR o code", "Open the repo with $VISUAL, $EDITOR or code"),
    (
        "Abre o selecciona una sesión para ver CPU, RAM y latencia.",
        "Open or select a session to see CPU, RAM and latency.",
    ),
    ("Abre otra pestaña para dividir el área.", "Open another tab to split the area."),
    ("Abre un terminal para buscar.", "Open a terminal to search."),
    ("Abre un terminal para dividir el área.", "Open a terminal to split the area."),
    ("Abre un terminal para insertar el snippet.", "Open a terminal to insert the snippet."),
    (
        "Abre una pestaña SSH guardada para ver sus archivos.",
        "Open a saved SSH tab to browse its files.",
    ),
    (
        "Abre una pestaña SSH guardada para ver sus reenvíos.",
        "Open a saved SSH tab to manage its forwards.",
    ),
    ("Abre una pestaña para insertar la ruta adjunta.", "Open a tab to insert the attached path."),
    ("Actualizar ahora", "Refresh now"),
    ("Agente SSH", "SSH agent"),
    ("Aplicación de pantalla completa detectada", "Full-screen application detected"),
    ("Atrás", "Back"),
    ("Autenticación", "Authentication"),
    ("Autenticación cancelada.", "Authentication cancelled."),
    ("Autenticación interactiva", "Interactive authentication"),
    ("Avatar de Gravatar guardado en caché.", "Gravatar avatar cached."),
    (
        "Avatar recortado. Guarda el perfil para aplicarlo.",
        "Avatar cropped. Save the profile to apply it.",
    ),
    (
        "Añade los hosts de ~/.ssh/config que aún no estén guardados",
        "Add hosts from ~/.ssh/config that are not saved yet",
    ),
    ("Añadir un host SSH", "Add an SSH host"),
    ("Añadir worktree", "Add worktree"),
    ("Aún no hay hosts guardados.", "No saved hosts yet."),
    ("Aún no hay métricas. Abre una sesión activa.", "No metrics yet. Open an active session."),
    (
        "Aún no tienes snippets. Guarda comandos frecuentes.",
        "No snippets yet. Save frequent commands.",
    ),
    ("Broadcast a pestañas", "Broadcast to tabs"),
    ("Buscar en la conversación (Ctrl+F)", "Search the conversation (Ctrl+F)"),
    ("CARGA MEDIA", "LOAD AVERAGE"),
    ("CONTENEDOR", "CONTAINER"),
    ("CPU (últimas muestras)", "CPU (latest samples)"),
    ("Cambiar a esta ventana (select-window)", "Switch to this window (select-window)"),
    ("Cambiar el grupo de los hosts seleccionados", "Change the group of selected hosts"),
    ("Cerrar el panel secundario (Ctrl+Shift+W)", "Close the secondary pane (Ctrl+Shift+W)"),
    ("Cerrar la ventana activa (kill-window)", "Close the active window (kill-window)"),
    ("Cerrar pestaña", "Close tab"),
    ("Chat", "Chat"),
    ("Clave privada", "Private key"),
    ("Comando", "Command"),
    ("Commit creado.", "Commit created."),
    (
        "Completa el onboarding para cambiar la apariencia.",
        "Finish onboarding to change the appearance.",
    ),
    ("Completar snippet", "Complete snippet"),
    ("Conecta sin guardar el host en el vault.", "Connect without saving the host to the vault."),
    ("Conexión rápida abierta.", "Quick connect opened."),
    ("Confiar y guardar", "Trust and save"),
    ("Confirmar", "Confirm"),
    ("Continuar", "Continue"),
    ("Contraseña", "Password"),
    (
        "Conversación exportada en Markdown y copiada al portapapeles.",
        "Conversation exported as Markdown and copied to the clipboard.",
    ),
    ("Copiar comando", "Copy command"),
    ("Copiar la conversación en Markdown", "Copy the conversation as Markdown"),
    ("Copiar salida", "Copy output"),
    ("Copiar todo", "Copy all"),
    ("Crea tu perfil para editarlo.", "Create your profile to edit it."),
    ("Crear rama", "Create branch"),
    ("Ctrl+clic para abrir en el navegador", "Ctrl+click to open in the browser"),
    ("Distinguir mayúsculas y minúsculas", "Case sensitive"),
    ("Duplicar", "Duplicate"),
    ("Editar", "Edit"),
    ("El dictado superó el tiempo límite de 60 s.", "Dictation exceeded the 60 s limit."),
    (
        "El modo control de tmux solo está soportado en Linux y macOS.",
        "tmux control mode is only supported on Linux and macOS.",
    ),
    (
        "El servidor dejó de esperar la respuesta de autenticación.",
        "The server stopped waiting for the authentication response.",
    ),
    ("Eliminar host", "Delete host"),
    ("Eliminar hosts", "Delete hosts"),
    ("Eliminar los hosts seleccionados", "Delete selected hosts"),
    ("Eliminar snippet", "Delete snippet"),
    ("Empezar", "Get started"),
    ("Entendido", "Got it"),
    ("Enviar este comando otra vez al terminal", "Send this command to the terminal again"),
    ("Enviar un comando a varias pestañas", "Send a command to several tabs"),
    (
        "Envía el mismo comando a las pestañas seleccionadas.",
        "Send the same command to the selected tabs.",
    ),
    (
        "Escribe profile-export.json en el directorio de datos",
        "Write profile-export.json to the data directory",
    ),
    ("Escribe un comando para enviar.", "Type a command to send."),
    ("Esta máquina", "This machine"),
    ("Estado", "Status"),
    (
        "Este host no abre shell; se muestran métricas y utilidades.",
        "This host does not open a shell; metrics and utilities are shown.",
    ),
    ("Este terminal pide atención", "This terminal wants attention"),
    ("Favorito", "Favorite"),
    ("Guardar un comando reutilizable", "Save a reusable command"),
    ("Host duplicado.", "Host duplicated."),
    ("Host eliminado.", "Host deleted."),
    ("Host guardado.", "Host saved."),
    ("Huella SHA-256", "SHA-256 fingerprint"),
    ("Identificador de host inválido.", "Invalid host identifier."),
    ("Identificador de snippet inválido.", "Invalid snippet identifier."),
    (
        "Importa vault-export.json y omite hosts y snippets que ya existan",
        "Import vault-export.json and skip hosts and snippets that already exist",
    ),
    ("Inicializar", "Initialize"),
    ("Insertar", "Insert"),
    (
        "Intervalo de sondeo configurado en config.json (1–300 s).",
        "Poll interval configured in config.json (1–300 s).",
    ),
    ("La apariencia está en «Tu perfil».", "Appearance is under “Your profile”."),
    (
        "La solicitud de autenticación ya no estaba activa.",
        "The authentication request was no longer active.",
    ),
    ("Las respuestas no se guardan ni se registran.", "Answers are neither stored nor logged."),
    (
        "Lee profile-export.json del directorio de datos",
        "Read profile-export.json from the data directory",
    ),
    (
        "Local o remoto. Chat para el día a día, terminal real para TUIs.",
        "Local or remote. Chat for everyday work, real terminal for TUIs.",
    ),
    (
        "Los hosts, snippets y contraseñas no se borran.",
        "Hosts, snippets and passwords are not deleted.",
    ),
    ("Los reenvíos usan la conexión SSH de este host.", "Forwards use this host's SSH connection."),
    (
        "Los secretos se guardan aparte, nunca en la base de datos.",
        "Secrets are stored separately, never in the database.",
    ),
    ("MUESTRA", "SAMPLE"),
    ("Marca varios hosts para actuar en bloque", "Mark several hosts to act on them in bulk"),
    ("Marcar los hosts seleccionados como favoritos", "Mark selected hosts as favorites"),
    ("Midiendo el servidor…", "Measuring the server…"),
    ("Mover", "Move"),
    ("Mover a grupo", "Move to group"),
    ("Mover a grupo…", "Move to group…"),
    ("Mover a la derecha", "Move right"),
    ("Mover a la izquierda", "Move left"),
    ("Muestra la página anterior del historial", "Show the previous history page"),
    ("No hay pestaña que cerrar.", "There is no tab to close."),
    ("No hay pestañas abiertas.", "No open tabs."),
    ("No hay reenvíos activos.", "No active forwards."),
    ("No hay repositorio git para abrir cambios.", "No git repository to open changes."),
    ("No hay un destino git para refrescar.", "No git target to refresh."),
    ("No hay un perfil para exportar.", "No profile to export."),
    ("Nueva ventana (new-window)", "New window (new-window)"),
    (
        "Onboarding reabierto; tu perfil sigue guardado.",
        "Onboarding reopened; your profile is still saved.",
    ),
    ("PANEL SECUNDARIO", "SECONDARY PANE"),
    ("PROCESOS", "PROCESSES"),
    ("Paleta de comandos", "Command palette"),
    ("Perfil creado. ¡Bienvenido a Arka!", "Profile created. Welcome to Arka!"),
    ("Perfil importado.", "Profile imported."),
    ("Rechazar", "Reject"),
    ("Recorta al centro y guarda 256×256", "Center-crop and save 256×256"),
    ("Recursivo", "Recursive"),
    ("Reemplazar", "Replace"),
    ("Reenvío detenido.", "Forward stopped."),
    ("Reenvío iniciado.", "Forward started."),
    ("Ruta del respaldo copiada al portapapeles.", "Backup path copied to the clipboard."),
    (
        "Ruta insertada en el composer. Los archivos no se suben.",
        "Path inserted into the composer. Files are not uploaded.",
    ),
    ("SNIPPETS", "SNIPPETS"),
    ("SSH · PTY · métricas", "SSH · PTY · metrics"),
    ("Se usa en acentos, burbujas y botones.", "Used for accents, bubbles and buttons."),
    ("Selecciona al menos un host.", "Select at least one host."),
    ("Sin coincidencias.", "No matches."),
    ("Sincronizar perfil", "Sync profile"),
    ("Snippet eliminado.", "Snippet deleted."),
    ("Snippet guardado.", "Snippet saved."),
    ("Submódulos actualizados.", "Submodules updated."),
    ("Sugerencias", "Suggestions"),
    ("Tab para completar", "Tab to complete"),
    (
        "También puedes conectar desde la lista de hosts.",
        "You can also connect from the host list.",
    ),
    (
        "Terminal con conversación, SSH y salud del servidor.",
        "Terminal with conversation, SSH and server health.",
    ),
    ("Tu perfil", "Your profile"),
    (
        "Tu terminal SSH, con conversación y métricas.",
        "Your SSH terminal, with conversation and metrics.",
    ),
    (
        "Tus hosts, snippets y contraseñas se conservan.",
        "Your hosts, snippets and passwords are kept.",
    ),
    ("UPTIME", "UPTIME"),
    (
        "Usa SSH_AUTH_SOCK (soporte de agente en curso).",
        "Uses SSH_AUTH_SOCK (agent support in progress).",
    ),
    ("Usa SSH_AUTH_SOCK.", "Uses SSH_AUTH_SOCK."),
    (
        "Vacío quita el grupo y los deja en «Sin grupo».",
        "Empty removes the group and leaves them in “No group”.",
    ),
    ("Ver copia", "View copy"),
    ("Ver diff, stage/unstage y commit", "View diff, stage/unstage and commit"),
    ("Verificación de host key", "Host key verification"),
    ("Volver a detectar rama y estado", "Detect branch and status again"),
    ("Volver a iniciales o Gravatar", "Back to initials or Gravatar"),
    (
        "Vuelve a ver el asistente sin borrar tu perfil",
        "See the assistant again without deleting your profile",
    ),
    ("Worktrees del repositorio", "Repository worktrees"),
    ("Ya hay un dictado en curso.", "A dictation is already running."),
    ("ahora", "now"),
    ("cada 2 s", "every 2 s"),
    ("cliente terminado", "client finished"),
    ("datos", "data"),
    ("detectando git…", "detecting git…"),
    ("el teclado no se reenvía al panel", "keyboard is not forwarded to the pane"),
    ("git submodule update", "git submodule update"),
    ("iniciando…", "starting…"),
    ("leyendo git…", "reading git…"),
    ("png, jpg, webp o gif · máx. 2 MiB", "png, jpg, webp or gif · max. 2 MiB"),
    ("sin datos de métricas", "no metrics data"),
    ("sin repositorio git", "no git repository"),
    ("sin submódulos", "no submodules"),
    ("sin worktrees", "no worktrees"),
    ("terminal", "terminal"),
    ("tmux terminó.", "tmux finished."),
    ("voice_command está vacío o mal formado.", "voice_command is empty or malformed."),
    ("↑↓ mover · Enter ejecutar · Esc cerrar", "↑↓ move · Enter run · Esc close"),
    ("Conexión directa, sin bastión.", "Direct connection, no bastion."),
    (
        "El bastión elegido crea un ciclo en la cadena de jump hosts; elige otro.",
        "The selected bastion creates a cycle in the jump host chain; choose another.",
    ),
    ("El comando del snippet no puede estar vacío.", "The snippet command cannot be empty."),
    ("El hostname o IP es obligatorio.", "Hostname or IP is required."),
    ("El multiplicador de carga debe ser un número.", "The load multiplier must be a number."),
    ("El nombre no puede estar vacío.", "The name cannot be empty."),
    ("El puerto debe estar entre 1 y 65535.", "The port must be between 1 and 65535."),
    (
        "El puerto debe ser un número entre 1 y 65535.",
        "The port must be a number between 1 and 65535.",
    ),
    ("El usuario SSH es obligatorio.", "The SSH user is required."),
    ("Escribe la contraseña SSH.", "Enter the SSH password."),
    ("Ese email no parece válido.", "That email does not look valid."),
    ("Falta el identificador del host.", "The host identifier is missing."),
    ("Falta el identificador del snippet.", "The snippet identifier is missing."),
    ("Identificador de bastión inválido.", "Invalid bastion identifier."),
    ("Identificador de host inválido.", "Invalid host identifier."),
    ("Identificador de snippet inválido.", "Invalid snippet identifier."),
    ("Indica la ruta de la clave privada.", "Enter the private key path."),
    ("Ponle un nombre al host.", "Give the host a name."),
    ("Ponle un nombre al snippet.", "Give the snippet a name."),
    ("Usa un color con formato #RRGGBB.", "Use a #RRGGBB color."),
    ("este host", "this host"),
    ("sin clave registrada en known_hosts", "no key registered in known_hosts"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanish_is_the_source_and_english_overrides_known_keys() {
        assert_eq!(translate(Lang::Es, "Cerrar"), "Cerrar");
        assert_eq!(translate(Lang::En, "Cerrar"), "Close");
        assert_eq!(translate(Lang::En, "clave sin traducir"), "clave sin traducir");
    }

    #[test]
    fn language_ids_roundtrip() {
        for lang in Lang::ALL {
            assert_eq!(Lang::parse(lang.id()), Some(lang));
        }
        assert_eq!(Lang::parse("ES"), Some(Lang::Es));
        assert_eq!(Lang::parse("english"), Some(Lang::En));
        assert_eq!(Lang::parse("fr"), None);
    }

    #[test]
    fn the_dictionary_has_no_empty_values() {
        for (source, target) in EN {
            assert!(!source.is_empty());
            assert!(!target.is_empty(), "clave sin traducción: {source}");
        }
    }
}
