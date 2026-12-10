//! Opt-in local diagnostics: crash reports and consent-gated counters.
//!
//! Nothing here uses the network. Crash reports and telemetry are written only
//! when the user turns them on in `config.json`:
//!
//! * `"crash_reports": "local"` appends a report to
//!   `<data_dir>/crashes/crash-<timestamp>.log` when the process panics. The
//!   last [`MAX_CRASH_REPORTS`] reports are kept.
//! * `"telemetry": true` increments local counters in
//!   `<data_dir>/telemetry.json` on launch and on a recorded crash.
//!
//! Reports contain only the panic message, its location, the thread name and
//! (when `RUST_BACKTRACE` is set) a short backtrace. They never include the
//! configuration, environment, command line, terminal output or secrets.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub const CRASH_DIR_NAME: &str = "crashes";
pub const CRASH_FILE_PREFIX: &str = "crash-";
pub const CRASH_FILE_SUFFIX: &str = ".log";
pub const MAX_CRASH_REPORTS: usize = 20;
pub const MAX_REPORT_BYTES: usize = 64 * 1024;
pub const MAX_BACKTRACE_LINES: usize = 40;
pub const TELEMETRY_FILE_NAME: &str = "telemetry.json";
pub const TELEMETRY_VERSION: u32 = 1;

/// Marker appended when a section or the whole report is shortened.
const TRUNCATION_MARKER: &str = "[recortado]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReport {
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub version: String,
    pub os: String,
    pub thread: Option<String>,
    pub location: Option<String>,
    pub message: String,
    pub backtrace: Option<String>,
}

impl CrashReport {
    /// Renders the report. Single-line fields are flattened so a message
    /// cannot forge extra sections, and the result never exceeds
    /// [`MAX_REPORT_BYTES`].
    #[must_use]
    pub fn format(&self) -> String {
        let mut text = String::new();
        text.push_str("Arka Terminal - informe de fallo local\n");
        text.push_str(&format!(
            "timestamp: {}\n",
            self.timestamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        ));
        text.push_str(&format!("version: {}\n", single_line(&self.version)));
        text.push_str(&format!("os: {}\n", single_line(&self.os)));
        text.push_str(&format!(
            "thread: {}\n",
            self.thread.as_deref().map_or_else(|| "desconocido".to_owned(), single_line)
        ));
        text.push_str(&format!(
            "location: {}\n",
            self.location.as_deref().map_or_else(|| "desconocida".to_owned(), single_line)
        ));
        text.push_str(&format!("message: {}\n", single_line(&self.message)));
        if let Some(backtrace) = &self.backtrace {
            text.push_str("backtrace:\n");
            let mut lines = backtrace.lines();
            for line in lines.by_ref().take(MAX_BACKTRACE_LINES) {
                text.push_str(line.trim_end());
                text.push('\n');
            }
            if lines.next().is_some() {
                text.push_str(TRUNCATION_MARKER);
                text.push('\n');
            }
        }
        truncate_to_limit(&mut text, MAX_REPORT_BYTES);
        text
    }
}

/// Flattens a value that must stay on a single line: no CR/LF or tabs.
fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Truncates `text` on a UTF-8 boundary and appends the truncation marker.
fn truncate_to_limit(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let marker = format!("\n{TRUNCATION_MARKER}\n");
    let budget = limit.saturating_sub(marker.len());
    let mut end = budget.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(&marker);
}

#[must_use]
pub fn report_file_name(timestamp: chrono::DateTime<chrono::Utc>) -> String {
    format!("{CRASH_FILE_PREFIX}{}{CRASH_FILE_SUFFIX}", timestamp.format("%Y%m%dT%H%M%S%.3fZ"))
}

#[must_use]
pub fn crashes_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(CRASH_DIR_NAME)
}

#[must_use]
pub fn telemetry_path(data_dir: &Path) -> PathBuf {
    data_dir.join(TELEMETRY_FILE_NAME)
}

/// Whether `path` looks like a crash report created by Arka.
fn is_crash_report(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
        name.starts_with(CRASH_FILE_PREFIX) && name.ends_with(CRASH_FILE_SUFFIX)
    })
}

/// Deletes the oldest crash reports so at most `keep` remain.
///
/// Names embed the timestamp, so lexicographic order is chronological. A
/// missing directory is not an error. Returns how many files were removed.
pub fn prune_crash_reports(dir: &Path, keep: usize) -> std::io::Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut reports: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_crash_report(path))
        .collect();
    if reports.len() <= keep {
        return Ok(0);
    }
    reports.sort();
    let excess = reports.len() - keep;
    let mut removed = 0;
    for path in reports.into_iter().take(excess) {
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Writes `report` into `dir` and applies the retention policy.
///
/// Errors are returned, never panicked: the panic hook that calls this must
/// not recurse into a second panic.
pub fn write_crash_report(dir: &Path, report: &CrashReport) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(report_file_name(report.timestamp));
    let mut file =
        std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&path)?;
    file.write_all(report.format().as_bytes())?;
    drop(file);
    set_private(&path);
    // Retention is best effort: the report is already on disk.
    let _ = prune_crash_reports(dir, MAX_CRASH_REPORTS);
    Ok(path)
}

#[cfg(unix)]
fn set_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private(_path: &Path) {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryEvent {
    Launch,
    Crash,
}

/// Explicit user decision about local counters. Disabled is the default and
/// makes every recorder a no-op, so no file is created or touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryConsent {
    enabled: bool,
}

impl TelemetryConsent {
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    #[must_use]
    pub fn is_enabled(self) -> bool {
        self.enabled
    }
}

/// Local counters stored in `telemetry.json`. There is no remote endpoint:
/// this document never leaves the data directory.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TelemetryDocument {
    pub version: u32,
    #[serde(default)]
    pub launches: u64,
    #[serde(default)]
    pub crashes: u64,
    #[serde(default)]
    pub last_updated: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for TelemetryDocument {
    fn default() -> Self {
        Self { version: TELEMETRY_VERSION, launches: 0, crashes: 0, last_updated: None }
    }
}

/// Reads the local counters. Missing or corrupt files yield `None`; neither
/// case is an error because counters are strictly best effort.
#[must_use]
pub fn load_telemetry(data_dir: &Path) -> Option<TelemetryDocument> {
    let raw = std::fs::read_to_string(telemetry_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Increments one counter when consent is enabled.
///
/// Returns whether anything was written. Without consent the data directory is
/// not even created. The file is replaced atomically and kept `0600` on Unix.
pub fn record_telemetry(
    data_dir: &Path,
    consent: TelemetryConsent,
    event: TelemetryEvent,
) -> std::io::Result<bool> {
    if !consent.is_enabled() {
        return Ok(false);
    }
    std::fs::create_dir_all(data_dir)?;
    let mut document = load_telemetry(data_dir).unwrap_or_default();
    document.version = TELEMETRY_VERSION;
    match event {
        TelemetryEvent::Launch => document.launches = document.launches.saturating_add(1),
        TelemetryEvent::Crash => document.crashes = document.crashes.saturating_add(1),
    }
    document.last_updated = Some(chrono::Utc::now());
    let json = serde_json::to_vec_pretty(&document)
        .map_err(|error| std::io::Error::other(format!("telemetría local inválida: {error}")))?;
    let path = telemetry_path(data_dir);
    let temporary = data_dir.join(format!("{TELEMETRY_FILE_NAME}.tmp"));
    {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(&json)?;
        file.sync_all()?;
    }
    set_private(&temporary);
    std::fs::rename(&temporary, &path)?;
    set_private(&path);
    Ok(true)
}

/// Runtime switches read from `config.json` by [`activate`].
#[derive(Debug, Clone)]
pub struct CrashHookOptions {
    pub data_dir: PathBuf,
    pub write_reports: bool,
    pub count_telemetry: bool,
}

/// Guards against a panic inside the panic hook (for example an allocation or
/// formatting failure) recursing forever.
static INSIDE_HOOK: AtomicBool = AtomicBool::new(false);

/// Installs a panic hook that keeps the previous behavior (stderr output) and,
/// when enabled, writes a local report and/or counts the crash.
///
/// Everything the hook does is best effort and wrapped so a failure can never
/// replace the original panic with a second one.
pub fn install_crash_hook(options: CrashHookOptions) {
    if !options.write_reports && !options.count_telemetry {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        if INSIDE_HOOK.swap(true, Ordering::SeqCst) {
            return;
        }
        let options = options.clone();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if options.count_telemetry {
                let _ = record_telemetry(
                    &options.data_dir,
                    TelemetryConsent::new(true),
                    TelemetryEvent::Crash,
                );
            }
            if options.write_reports {
                let report = report_from_panic(info);
                let _ = write_crash_report(&crashes_dir(&options.data_dir), &report);
            }
        }));
        let _ = outcome;
        INSIDE_HOOK.store(false, Ordering::SeqCst);
    }));
}

fn report_from_panic(info: &std::panic::PanicHookInfo<'_>) -> CrashReport {
    let location = info
        .location()
        .map(|location| format!("{}:{}:{}", location.file(), location.line(), location.column()));
    CrashReport {
        timestamp: chrono::Utc::now(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        thread: std::thread::current().name().map(str::to_owned),
        location,
        message: panic_message(info.payload()),
        backtrace: requested_backtrace(),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic sin mensaje".to_owned()
    }
}

/// `RUST_BACKTRACE=1` (or any value except `0`) asks for a backtrace. It is
/// cached at the first panic so the hook does not depend on later mutation.
fn requested_backtrace() -> Option<String> {
    let requested = std::env::var("RUST_BACKTRACE").is_ok_and(|value| value.trim() != "0");
    requested.then(|| std::backtrace::Backtrace::force_capture().to_string())
}

/// Applies the diagnostics configuration at startup.
///
/// Installs the hook when either feature is on, prunes old reports and records
/// the launch counter. Returns Spanish warnings for non-fatal failures; a
/// failed launch counter never blocks startup.
#[must_use]
pub fn activate(data_dir: &Path, crash_reports: bool, telemetry: bool) -> Vec<String> {
    let mut warnings = Vec::new();
    if !crash_reports && !telemetry {
        return warnings;
    }
    if crash_reports {
        let dir = crashes_dir(data_dir);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            warnings.push(format!(
                "No se pudo preparar el directorio de informes de fallo {}: {error}",
                dir.display()
            ));
        } else if let Err(error) = prune_crash_reports(&dir, MAX_CRASH_REPORTS) {
            warnings.push(format!(
                "No se pudieron limpiar los informes de fallo en {}: {error}",
                dir.display()
            ));
        }
    }
    install_crash_hook(CrashHookOptions {
        data_dir: data_dir.to_path_buf(),
        write_reports: crash_reports,
        count_telemetry: telemetry,
    });
    if telemetry {
        match record_telemetry(data_dir, TelemetryConsent::new(true), TelemetryEvent::Launch) {
            Ok(_) => {}
            Err(error) => warnings.push(format!(
                "No se pudo registrar la telemetría local en {}: {error}",
                telemetry_path(data_dir).display()
            )),
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_root(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("arka-diag-{label}-{}-{serial}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    fn timestamp() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2026, 12, 10, 21, 30, 15).single().unwrap()
    }

    fn sample_report() -> CrashReport {
        CrashReport {
            timestamp: timestamp(),
            version: "0.1.0".to_owned(),
            os: "linux x86_64".to_owned(),
            thread: Some("main".to_owned()),
            location: Some("crates/arka-ui/src/app.rs:42:9".to_owned()),
            message: "índice fuera de rango".to_owned(),
            backtrace: None,
        }
    }

    #[test]
    fn formatter_includes_the_expected_fields() {
        let report = sample_report();

        let text = report.format();

        assert!(text.contains("Arka Terminal"), "falta el encabezado: {text}");
        assert!(text.contains("2026-12-10T21:30:15"), "falta el timestamp: {text}");
        assert!(text.contains("0.1.0"), "falta la versión: {text}");
        assert!(text.contains("linux x86_64"), "falta el sistema: {text}");
        assert!(text.contains("main"), "falta el hilo: {text}");
        assert!(text.contains("app.rs:42:9"), "falta la ubicación: {text}");
        assert!(text.contains("índice fuera de rango"), "falta el mensaje: {text}");
        assert!(!text.contains("backtrace:"), "sin RUST_BACKTRACE no hay sección: {text}");
    }

    #[test]
    fn formatter_keeps_single_line_fields_on_one_line() {
        let mut report = sample_report();
        report.message = "primera línea\nsegunda línea\r\ntercera".to_owned();
        report.location = Some("a.rs:1:1\nb.rs:2:2".to_owned());

        let text = report.format();

        assert!(!text.contains('\r'), "no debe quedar CR: {text:?}");
        assert!(
            text.contains("primera línea segunda línea  tercera"),
            "mensaje inesperado: {text}"
        );
        assert_eq!(
            text.lines().filter(|line| line.starts_with("message:")).count(),
            1,
            "el mensaje no debe inyectar líneas nuevas: {text}"
        );
        assert_eq!(
            text.lines().filter(|line| line.starts_with("location:")).count(),
            1,
            "la ubicación no debe inyectar líneas nuevas: {text}"
        );
    }

    #[test]
    fn formatter_includes_a_short_backtrace_when_available() {
        let mut report = sample_report();
        let trace: String = (0..200).map(|index| format!("frame {index}\n")).collect();
        report.backtrace = Some(trace);

        let text = report.format();

        assert!(text.contains("backtrace:"), "debe haber sección de backtrace: {text}");
        assert!(
            text.lines().filter(|line| line.starts_with("frame ")).count() <= MAX_BACKTRACE_LINES,
            "el backtrace debe recortarse a {MAX_BACKTRACE_LINES} líneas"
        );
        assert!(text.contains("[recortado]"), "debe marcar el recorte: {text}");
    }

    #[test]
    fn formatter_caps_the_report_size() {
        let mut report = sample_report();
        report.message = "a".repeat(MAX_REPORT_BYTES * 2);

        let text = report.format();

        assert!(text.len() <= MAX_REPORT_BYTES, "informe demasiado grande: {} bytes", text.len());
        assert!(text.contains("[recortado]"), "debe marcar el recorte del informe");
    }

    #[test]
    fn report_names_sort_chronologically() {
        let early = report_file_name(timestamp());
        let late = report_file_name(timestamp() + chrono::Duration::milliseconds(500));

        assert!(early.starts_with(CRASH_FILE_PREFIX), "prefijo inesperado: {early}");
        assert!(early.ends_with(CRASH_FILE_SUFFIX), "sufijo inesperado: {early}");
        assert!(early < late, "los nombres deben ordenar por tiempo: {early} vs {late}");
        assert!(!early.contains(':'), "el nombre no debe llevar ':' (incompatible con Windows)");
    }

    #[test]
    fn retention_keeps_the_newest_reports() {
        let dir = temp_root("retention");
        std::fs::create_dir_all(&dir).unwrap();
        for index in 1..=25 {
            std::fs::write(dir.join(format!("crash-{index:04}.log")), "x").unwrap();
        }
        std::fs::write(dir.join("nota.txt"), "no se toca").unwrap();

        let removed = prune_crash_reports(&dir, MAX_CRASH_REPORTS).unwrap();

        assert_eq!(removed, 5, "debe borrar los más antiguos");
        assert!(!dir.join("crash-0001.log").exists(), "el más antiguo debe desaparecer");
        assert!(!dir.join("crash-0005.log").exists());
        assert!(dir.join("crash-0006.log").exists(), "debe conservar los últimos");
        assert!(dir.join("crash-0025.log").exists());
        assert!(dir.join("nota.txt").exists(), "solo borra informes de fallo");
    }

    #[test]
    fn retention_on_a_missing_directory_is_a_no_op() {
        let dir = temp_root("retention-missing");

        assert_eq!(prune_crash_reports(&dir, MAX_CRASH_REPORTS).unwrap(), 0);
    }

    #[test]
    fn writing_a_report_creates_the_directory_and_prunes() {
        let data_dir = temp_root("write");
        let dir = crashes_dir(&data_dir);
        std::fs::create_dir_all(&dir).unwrap();
        for index in 1..=MAX_CRASH_REPORTS {
            std::fs::write(dir.join(format!("crash-{index:04}.log")), "x").unwrap();
        }

        let path = write_crash_report(&dir, &sample_report()).unwrap();

        assert!(path.starts_with(&dir));
        assert!(path.exists(), "el informe debe existir: {}", path.display());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("índice fuera de rango"));
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).count(),
            MAX_CRASH_REPORTS,
            "debe conservar como máximo {MAX_CRASH_REPORTS} informes"
        );
    }

    #[test]
    fn a_failing_write_returns_an_error_instead_of_panicking() {
        let root = temp_root("write-fail");
        std::fs::create_dir_all(&root).unwrap();
        let blocked = root.join("crashes");
        std::fs::write(&blocked, "un archivo ocupa el nombre del directorio").unwrap();

        let outcome = write_crash_report(&blocked, &sample_report());

        assert!(outcome.is_err(), "un directorio inutilizable debe devolver error");
    }

    #[test]
    fn consent_gate_blocks_every_write() {
        let data_dir = temp_root("consent-off");

        let recorded =
            record_telemetry(&data_dir, TelemetryConsent::new(false), TelemetryEvent::Launch)
                .unwrap();

        assert!(!recorded, "sin consentimiento no se registra nada");
        assert!(
            !telemetry_path(&data_dir).exists(),
            "sin consentimiento no se crea el archivo de telemetría"
        );
        assert!(!data_dir.exists(), "sin consentimiento no se crea el directorio");
    }

    #[test]
    fn counters_accumulate_when_consent_is_enabled() {
        let data_dir = temp_root("consent-on");
        let consent = TelemetryConsent::new(true);

        assert!(record_telemetry(&data_dir, consent, TelemetryEvent::Launch).unwrap());
        assert!(record_telemetry(&data_dir, consent, TelemetryEvent::Launch).unwrap());
        assert!(record_telemetry(&data_dir, consent, TelemetryEvent::Crash).unwrap());

        let document = load_telemetry(&data_dir).expect("debe leer el archivo de telemetría");
        assert_eq!(document.version, TELEMETRY_VERSION);
        assert_eq!(document.launches, 2);
        assert_eq!(document.crashes, 1);
        assert!(document.last_updated.is_some(), "debe guardar la última actualización");

        let entries: Vec<_> = std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from(TELEMETRY_FILE_NAME)]);
    }

    #[test]
    fn activation_is_a_no_op_when_both_options_are_off() {
        let data_dir = temp_root("activate-off");

        let warnings = activate(&data_dir, false, false);

        assert!(warnings.is_empty(), "sin opciones no hay avisos: {warnings:?}");
        assert!(!data_dir.exists(), "sin opciones no se crea nada");
    }

    #[test]
    fn a_corrupt_counter_file_is_reset_without_failing() {
        let data_dir = temp_root("telemetry-corrupt");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(telemetry_path(&data_dir), "{ esto no es JSON").unwrap();

        assert!(load_telemetry(&data_dir).is_none(), "un archivo corrupto no se interpreta");
        assert!(record_telemetry(&data_dir, TelemetryConsent::new(true), TelemetryEvent::Crash)
            .unwrap());

        let document = load_telemetry(&data_dir).expect("debe reescribir el archivo");
        assert_eq!(document.launches, 0);
        assert_eq!(document.crashes, 1);
    }
}
