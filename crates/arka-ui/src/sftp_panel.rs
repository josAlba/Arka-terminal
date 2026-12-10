//! SFTP file manager modal (ARK-111).
//!
//! The panel is synchronous, like the git «Cambios» modal: every action
//! dispatches an existing `FileTransfer` command through [`Application`] and
//! refreshes the listing in place. All user-facing copy is Spanish.
//!
//! Pure logic (path arithmetic, byte formatting, preview truncation, sorting
//! and input validation) lives in free functions so it can be unit tested
//! without an egui context or a live SSH connection.

use std::{path::Path, path::PathBuf};

use arka_application::{
    Application, RemoteEntry, SftpDelete, SftpList, SftpMkdir, SftpRead, SftpRename, SftpWrite,
    MAX_FILE_READ_LIMIT,
};
use arka_domain::HostId;
use chrono::{DateTime, Local};
use egui::{Align, Align2, Layout, RichText, Vec2};

use crate::theme;

/// Bytes rendered in a text preview (200 KiB).
pub const PREVIEW_LIMIT: usize = 200 * 1024;

/// Largest local file accepted for upload (16 MiB), matching the SFTP read cap.
pub const UPLOAD_LIMIT: u64 = 16 * 1024 * 1024;

/// Directory under the data dir where downloads are written.
pub const DOWNLOAD_DIR: &str = "arka-downloads";

/// Result of turning raw remote bytes into something safe to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePreview {
    /// Valid UTF-8 text; `truncated` means only the first
    /// [`PREVIEW_LIMIT`] bytes were shown.
    Text { text: String, truncated: bool },
    /// Not renderable as text. `bytes` is the real file size when known.
    Binary { bytes: usize },
}

/// Joins two remote path fragments, collapsing duplicate separators.
#[must_use]
pub fn join_path(base: &str, name: &str) -> String {
    let base = normalize_path(base);
    let name = name.trim_matches('/');
    if name.is_empty() {
        return base;
    }
    if base == "/" {
        format!("/{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// Parent of `path`; the root is its own parent.
#[must_use]
pub fn parent_path(path: &str) -> String {
    let normalized = normalize_path(path);
    match normalized.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => normalized[..index].to_owned(),
    }
}

/// Normalizes a remote path to an absolute form with single separators.
///
/// `..` is intentionally preserved: callers reject it before dispatching so the
/// UI never silently normalizes a path the user did not ask for.
#[must_use]
pub fn normalize_path(path: &str) -> String {
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Breadcrumb entries as `(label, target path)`, starting at `/`.
#[must_use]
pub fn breadcrumbs(path: &str) -> Vec<(String, String)> {
    let normalized = normalize_path(path);
    let mut crumbs = vec![("/".to_owned(), "/".to_owned())];
    let mut current = String::new();
    for segment in normalized.split('/').filter(|segment| !segment.is_empty()) {
        current.push('/');
        current.push_str(segment);
        crumbs.push((segment.to_owned(), current.clone()));
    }
    crumbs
}

/// Humanized binary size with Spanish decimal comma (`1,5 KB`).
#[must_use]
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let rendered = if value.fract() == 0.0 { format!("{value:.0}") } else { format!("{value:.1}") };
    format!("{} {}", rendered.replace('.', ","), UNITS[unit])
}

/// Turns the first `limit` bytes into a renderable preview.
///
/// A file cut in the middle of a multibyte character is still text: the valid
/// prefix is kept. NUL bytes and invalid UTF-8 are reported as binary.
#[must_use]
pub fn preview_bytes(bytes: &[u8], limit: usize, total_bytes: usize) -> FilePreview {
    let truncated = bytes.len() > limit;
    let prefix = bytes.get(..bytes.len().min(limit)).unwrap_or_default();
    if prefix.contains(&0) {
        return FilePreview::Binary { bytes: total_bytes };
    }
    match std::str::from_utf8(prefix) {
        Ok(text) => FilePreview::Text { text: text.to_owned(), truncated },
        Err(error) if truncated && error.error_len().is_none() => {
            let valid = prefix.get(..error.valid_up_to()).unwrap_or_default();
            FilePreview::Text { text: String::from_utf8_lossy(valid).into_owned(), truncated: true }
        }
        Err(_) => FilePreview::Binary { bytes: total_bytes },
    }
}

/// Sorts entries with directories first and case-insensitive names after.
pub fn sort_entries(entries: &mut [RemoteEntry]) {
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// Formats an SFTP modification timestamp for the local timezone.
#[must_use]
pub fn format_modified(modified: Option<i64>) -> String {
    modified
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .map(|utc| utc.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".to_owned())
}

/// Rejects unsafe remote paths before any command is dispatched.
///
/// # Errors
///
/// Returns a Spanish message for empty paths, NUL bytes and any `..` segment.
pub fn validate_remote_input(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("La ruta remota no puede estar vacía.".to_owned());
    }
    if path.contains('\0') {
        return Err("La ruta remota no puede contener bytes nulos.".to_owned());
    }
    if path.split(['/', '\\']).any(|part| part == "..") {
        return Err("La ruta remota no puede contener «..».".to_owned());
    }
    Ok(())
}

/// Validates a single file or directory name typed by the user.
///
/// # Errors
///
/// Returns a Spanish message for empty names, `.`/`..`, separators or NUL.
pub fn validate_entry_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("El nombre no puede estar vacío.".to_owned());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("El nombre no puede ser «.» ni «..».".to_owned());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err("El nombre no puede contener barras.".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("El nombre no puede contener bytes nulos.".to_owned());
    }
    Ok(())
}

/// Returns a safe local file name for a download, or `None` when the remote
/// name could escape the download directory.
#[must_use]
pub fn safe_file_name(name: &str) -> Option<String> {
    validate_entry_name(name).ok().map(|()| name.trim().to_owned())
}

/// What the modal reports back to the shell after one frame.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SftpOutcome {
    pub close: bool,
    pub toast: Option<(String, bool)>,
}

struct PreviewState {
    path: String,
    preview: FilePreview,
    total: usize,
}

/// Ephemeral state of the SFTP modal.
pub struct SftpPanel {
    host_id: HostId,
    host_name: String,
    path: String,
    entries: Vec<RemoteEntry>,
    selected: Option<String>,
    preview: Option<PreviewState>,
    preview_error: Option<String>,
    upload_path: String,
    new_folder: String,
    rename_to: String,
    pending_delete: Option<RemoteEntry>,
    download_dir: PathBuf,
    error: Option<String>,
    notice: Option<String>,
}

impl SftpPanel {
    /// Opens the panel for a saved host and loads its initial directory.
    ///
    /// The initial path is always `/`: Arka does not know the remote home
    /// directory without shell integration, so it starts at the root.
    #[must_use]
    pub fn open(
        application: &Application,
        host_id: HostId,
        host_name: impl Into<String>,
        data_dir: &Path,
    ) -> Self {
        let mut panel = Self {
            host_id,
            host_name: host_name.into(),
            path: "/".to_owned(),
            entries: Vec::new(),
            selected: None,
            preview: None,
            preview_error: None,
            upload_path: String::new(),
            new_folder: String::new(),
            rename_to: String::new(),
            pending_delete: None,
            download_dir: data_dir.join(DOWNLOAD_DIR),
            error: None,
            notice: None,
        };
        panel.reload(application);
        panel
    }

    fn reload(&mut self, application: &Application) {
        match application.dispatch(SftpList { host_id: self.host_id, path: self.path.clone() }) {
            Ok(mut entries) => {
                sort_entries(&mut entries);
                self.entries = entries;
                self.error = None;
                let selected_is_present = self.selected.as_ref().is_some_and(|selected| {
                    self.entries.iter().any(|entry| &entry.path == selected)
                });
                if !selected_is_present {
                    self.selected = None;
                    self.preview = None;
                }
            }
            Err(error) => {
                self.entries.clear();
                self.selected = None;
                self.preview = None;
                self.error = Some(format!("No se pudo listar «{}»: {error}", self.path));
            }
        }
    }

    fn navigate(&mut self, application: &Application, target: impl Into<String>) {
        let target = normalize_path(&target.into());
        if let Err(message) = validate_remote_input(&target) {
            self.error = Some(message);
            return;
        }
        self.path = target;
        self.selected = None;
        self.preview = None;
        self.preview_error = None;
        self.notice = None;
        self.reload(application);
    }

    fn selected_entry(&self) -> Option<&RemoteEntry> {
        let selected = self.selected.as_deref()?;
        self.entries.iter().find(|entry| entry.path == selected)
    }

    fn preview_entry(&mut self, application: &Application, entry: &RemoteEntry) {
        if entry.is_dir {
            return;
        }
        if let Err(message) = validate_remote_input(&entry.path) {
            self.preview_error = Some(message);
            return;
        }
        match application.dispatch(SftpRead {
            host_id: self.host_id,
            path: entry.path.clone(),
            max_bytes: None,
        }) {
            Ok(bytes) => {
                let total = usize::try_from(entry.size).unwrap_or(usize::MAX);
                self.preview = Some(PreviewState {
                    path: entry.path.clone(),
                    preview: preview_bytes(&bytes, PREVIEW_LIMIT, total),
                    total,
                });
                self.preview_error = None;
            }
            Err(error) => {
                self.preview = None;
                self.preview_error = Some(format!("No se pudo leer «{}»: {error}", entry.name));
            }
        }
    }

    fn download(&mut self, application: &Application) -> Result<String, String> {
        let entry = self
            .selected_entry()
            .cloned()
            .filter(|entry| !entry.is_dir)
            .ok_or_else(|| "Selecciona un archivo para descargar.".to_owned())?;
        let name = safe_file_name(&entry.name)
            .ok_or_else(|| "El nombre remoto no se puede guardar con seguridad.".to_owned())?;
        let bytes = application
            .dispatch(SftpRead {
                host_id: self.host_id,
                path: entry.path.clone(),
                max_bytes: Some(MAX_FILE_READ_LIMIT),
            })
            .map_err(|error| format!("No se pudo descargar «{}»: {error}", entry.name))?;
        std::fs::create_dir_all(&self.download_dir)
            .map_err(|error| format!("No se pudo crear la carpeta de descargas: {error}"))?;
        let target = self.download_dir.join(&name);
        std::fs::write(&target, &bytes)
            .map_err(|error| format!("No se pudo guardar la descarga: {error}"))?;
        Ok(format!("Descargado «{}» en {}", entry.name, target.display()))
    }

    fn upload(&mut self, application: &Application) -> Result<String, String> {
        let source = self.upload_path.trim();
        if source.is_empty() {
            return Err("Escribe la ruta del archivo local que quieres subir.".to_owned());
        }
        let local = Path::new(source);
        let file_name = local
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "La ruta local no tiene un nombre de archivo válido.".to_owned())?;
        let name = safe_file_name(file_name)
            .ok_or_else(|| "El nombre del archivo local no es válido.".to_owned())?;
        let target = join_path(&self.path, &name);
        validate_remote_input(&target)?;
        let metadata = std::fs::metadata(local)
            .map_err(|error| format!("No se pudo leer «{source}»: {error}"))?;
        if !metadata.is_file() {
            return Err("La ruta local no es un archivo.".to_owned());
        }
        if metadata.len() > UPLOAD_LIMIT {
            return Err(format!(
                "El archivo supera el límite de {} para subir.",
                human_size(UPLOAD_LIMIT)
            ));
        }
        let data =
            std::fs::read(local).map_err(|error| format!("No se pudo leer «{source}»: {error}"))?;
        application
            .dispatch(SftpWrite { host_id: self.host_id, path: target.clone(), data })
            .map_err(|error| format!("No se pudo subir «{name}»: {error}"))?;
        self.upload_path.clear();
        self.reload(application);
        Ok(format!("Subido «{name}» a {}", self.path))
    }

    fn create_folder(&mut self, application: &Application) -> Result<String, String> {
        let name = self.new_folder.trim().to_owned();
        validate_entry_name(&name)?;
        let target = join_path(&self.path, &name);
        validate_remote_input(&target)?;
        application
            .dispatch(SftpMkdir { host_id: self.host_id, path: target })
            .map_err(|error| format!("No se pudo crear la carpeta «{name}»: {error}"))?;
        self.new_folder.clear();
        self.reload(application);
        Ok(format!("Carpeta «{name}» creada."))
    }

    fn rename_selected(&mut self, application: &Application) -> Result<String, String> {
        let entry = self
            .selected_entry()
            .cloned()
            .ok_or_else(|| "Selecciona un archivo o carpeta para renombrar.".to_owned())?;
        let name = self.rename_to.trim().to_owned();
        validate_entry_name(&name)?;
        let target = join_path(&self.path, &name);
        validate_remote_input(&target)?;
        if target == entry.path {
            return Err("El nombre nuevo es igual al actual.".to_owned());
        }
        application
            .dispatch(SftpRename { host_id: self.host_id, from: entry.path.clone(), to: target })
            .map_err(|error| format!("No se pudo renombrar «{}»: {error}", entry.name))?;
        self.rename_to.clear();
        self.reload(application);
        Ok(format!("«{}» ahora se llama «{name}».", entry.name))
    }

    fn delete_entry(
        &mut self,
        application: &Application,
        entry: &RemoteEntry,
    ) -> Result<String, String> {
        validate_remote_input(&entry.path)?;
        application
            .dispatch(SftpDelete {
                host_id: self.host_id,
                path: entry.path.clone(),
                is_dir: entry.is_dir,
            })
            .map_err(|error| format!("No se pudo borrar «{}»: {error}", entry.name))?;
        self.reload(application);
        Ok(format!("«{}» borrado.", entry.name))
    }

    fn report(&mut self, result: Result<String, String>, toast: &mut Option<(String, bool)>) {
        match result {
            Ok(message) => {
                self.error = None;
                self.notice = Some(message.clone());
                *toast = Some((message, false));
            }
            Err(message) => {
                self.error = Some(message.clone());
                *toast = Some((message, true));
            }
        }
    }

    /// Draws the modal and applies any action requested this frame.
    pub fn render(
        &mut self,
        ctx: &egui::Context,
        application: &Application,
        theme: &theme::Theme,
    ) -> SftpOutcome {
        let entries = self.entries.clone();
        let mut close = false;
        let mut navigate_to: Option<String> = None;
        let mut go_up = false;
        let mut refresh = false;
        let mut preview_path: Option<String> = None;
        let mut download = false;
        let mut upload = false;
        let mut create = false;
        let mut rename = false;
        let mut ask_delete: Option<RemoteEntry> = None;
        let mut toast: Option<(String, bool)> = None;

        egui::Window::new(format!("Archivos — {}", self.host_name))
            .collapsible(false)
            .resizable(true)
            .default_width(900.0)
            .default_height(580.0)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Ruta").small().color(theme.muted));
                    for (index, (label, target)) in breadcrumbs(&self.path).into_iter().enumerate()
                    {
                        if index > 0 {
                            ui.label(RichText::new("/").color(theme.muted));
                        }
                        if ui.link(RichText::new(label).monospace()).clicked() {
                            navigate_to = Some(target);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Subir").on_hover_text("Ir al directorio padre").clicked() {
                        go_up = true;
                    }
                    if ui.button("Actualizar").clicked() {
                        refresh = true;
                    }
                    if ui.button("Cerrar").clicked() {
                        close = true;
                    }
                });
                ui.separator();

                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(470.0, 350.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("sftp-entries")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    if entries.is_empty() {
                                        ui.label(
                                            RichText::new("carpeta vacía")
                                                .small()
                                                .color(theme.muted),
                                        );
                                    }
                                    for entry in &entries {
                                        let selected =
                                            self.selected.as_deref() == Some(entry.path.as_str());
                                        let marker = if entry.is_dir { "[dir]" } else { "[file]" };
                                        let size = if entry.is_dir {
                                            "—".to_owned()
                                        } else {
                                            human_size(entry.size)
                                        };
                                        let modified = format_modified(entry.modified);
                                        let name = if entry.is_dir {
                                            format!("{}/", entry.name)
                                        } else {
                                            entry.name.clone()
                                        };
                                        let label =
                                            format!("{marker} {name}  ·  {size}  ·  {modified}");
                                        let response = ui.selectable_label(
                                            selected,
                                            RichText::new(label).monospace(),
                                        );
                                        if response.clicked() {
                                            self.selected = Some(entry.path.clone());
                                            if !entry.is_dir {
                                                preview_path = Some(entry.path.clone());
                                            }
                                        }
                                        if response.double_clicked() && entry.is_dir {
                                            navigate_to = Some(entry.path.clone());
                                        }
                                    }
                                });
                        },
                    );
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.set_min_width(360.0);
                        if let Some(preview) = &self.preview {
                            ui.label(
                                RichText::new(&preview.path).small().monospace().color(theme.muted),
                            );
                            match &preview.preview {
                                FilePreview::Text { text, truncated } => {
                                    if *truncated {
                                        ui.label(
                                            RichText::new(format!(
                                                "Vista previa truncada a {} de {} bytes.",
                                                human_size(PREVIEW_LIMIT as u64),
                                                preview.total
                                            ))
                                            .small()
                                            .color(theme.amber),
                                        );
                                    }
                                    egui::ScrollArea::both()
                                        .id_salt("sftp-preview")
                                        .max_height(310.0)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(text)
                                                    .monospace()
                                                    .small()
                                                    .color(theme.text),
                                            );
                                        });
                                }
                                FilePreview::Binary { bytes } => {
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(format!("archivo binario ({bytes} bytes)"))
                                            .small()
                                            .color(theme.muted),
                                    );
                                }
                            }
                        } else if let Some(error) = &self.preview_error {
                            ui.label(RichText::new(error).small().color(theme.red));
                        } else {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Selecciona un archivo para ver su contenido.")
                                    .small()
                                    .color(theme.muted),
                            );
                        }
                    });
                });

                ui.add_space(4.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .button("Descargar")
                        .on_hover_text("Guarda el archivo seleccionado en la carpeta de descargas")
                        .clicked()
                    {
                        download = true;
                    }
                    if ui.button("Borrar").clicked() {
                        ask_delete = self.selected_entry().cloned();
                        if ask_delete.is_none() {
                            self.error =
                                Some("Selecciona un archivo o carpeta para borrar.".to_owned());
                        }
                    }
                    if ui.button("Renombrar").clicked() {
                        if let Some(entry) = self.selected_entry() {
                            self.rename_to = entry.name.clone();
                            rename = true;
                        } else {
                            self.error =
                                Some("Selecciona un archivo o carpeta para renombrar.".to_owned());
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Subir archivo local").small().color(theme.muted));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.upload_path)
                            .hint_text("/ruta/local/archivo")
                            .desired_width(300.0),
                    );
                    if ui.button("Subir archivo").clicked() {
                        upload = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Nueva carpeta").small().color(theme.muted));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_folder)
                            .hint_text("nombre")
                            .desired_width(220.0),
                    );
                    if ui.button("Crear carpeta").clicked() {
                        create = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Renombrar a").small().color(theme.muted));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.rename_to)
                            .hint_text("nuevo-nombre")
                            .desired_width(220.0),
                    );
                    if ui.button("Aplicar nombre").clicked() {
                        rename = true;
                    }
                });

                if let Some(notice) = &self.notice {
                    ui.add_space(4.0);
                    ui.label(RichText::new(notice).small().color(theme.green));
                }
                if let Some(error) = &self.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).small().color(theme.red));
                }
            });

        if close {
            return SftpOutcome { close: true, toast };
        }
        if go_up {
            let parent = parent_path(&self.path);
            self.navigate(application, parent);
        }
        if let Some(target) = navigate_to {
            self.navigate(application, target);
        }
        if refresh {
            self.reload(application);
        }
        if let Some(path) = preview_path {
            if let Some(entry) = entries.iter().find(|entry| entry.path == path).cloned() {
                self.preview_entry(application, &entry);
            }
        }
        if download {
            let result = self.download(application);
            self.report(result, &mut toast);
        }
        if upload {
            let result = self.upload(application);
            self.report(result, &mut toast);
        }
        if create {
            let result = self.create_folder(application);
            self.report(result, &mut toast);
        }
        if rename {
            let result = self.rename_selected(application);
            self.report(result, &mut toast);
        }
        if let Some(entry) = ask_delete {
            self.pending_delete = Some(entry);
        }

        if let Some(entry) = self.pending_delete.clone() {
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Confirmar borrado")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let suffix = if entry.is_dir { " y su contenido" } else { "" };
                    ui.label(format!("¿Borrar «{}»{suffix}?", entry.name));
                    ui.label(
                        RichText::new("Esta acción no se puede deshacer.")
                            .small()
                            .color(theme.muted),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Borrar").clicked() {
                            confirm = true;
                        }
                        if ui.button("Cancelar").clicked() {
                            cancel = true;
                        }
                    });
                });
            if confirm {
                let result = self.delete_entry(application, &entry);
                self.report(result, &mut toast);
                self.pending_delete = None;
            } else if cancel {
                self.pending_delete = None;
            }
        }

        SftpOutcome { close: false, toast }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, size: u64) -> RemoteEntry {
        RemoteEntry {
            name: name.to_owned(),
            path: format!("/{name}"),
            is_dir,
            size,
            modified: None,
        }
    }

    #[test]
    fn join_path_handles_root_and_redundant_separators() {
        assert_eq!(join_path("/", "home"), "/home");
        assert_eq!(join_path("/home", "usuario"), "/home/usuario");
        assert_eq!(join_path("/home/", "/usuario/"), "/home/usuario");
        assert_eq!(join_path("/", "/"), "/");
        assert_eq!(normalize_path("//home///usuario/"), "/home/usuario");
    }

    #[test]
    fn parent_path_stops_at_root() {
        assert_eq!(parent_path("/"), "/");
        assert_eq!(parent_path("/home"), "/");
        assert_eq!(parent_path("/home/usuario"), "/home");
        assert_eq!(parent_path("/home/usuario/"), "/home");
    }

    #[test]
    fn breadcrumbs_expose_every_segment() {
        let crumbs = breadcrumbs("/home/usuario");
        assert_eq!(
            crumbs,
            vec![
                ("/".to_owned(), "/".to_owned()),
                ("home".to_owned(), "/home".to_owned()),
                ("usuario".to_owned(), "/home/usuario".to_owned()),
            ]
        );
        assert_eq!(breadcrumbs("/"), vec![("/".to_owned(), "/".to_owned())]);
    }

    #[test]
    fn human_size_uses_binary_units_and_spanish_decimals() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1024), "1 KB");
        assert_eq!(human_size(1536), "1,5 KB");
        assert_eq!(human_size(1024 * 1024), "1 MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3 GB");
    }

    #[test]
    fn preview_keeps_text_and_flags_truncation() {
        let preview = preview_bytes(b"hola mundo", PREVIEW_LIMIT, 10);
        assert_eq!(preview, FilePreview::Text { text: "hola mundo".to_owned(), truncated: false });

        let preview = preview_bytes(b"hola mundo", 4, 10);
        assert_eq!(preview, FilePreview::Text { text: "hola".to_owned(), truncated: true });
    }

    #[test]
    fn preview_reports_binary_content() {
        assert_eq!(
            preview_bytes(&[0xff, 0xfe], PREVIEW_LIMIT, 2),
            FilePreview::Binary { bytes: 2 }
        );
        assert_eq!(preview_bytes(b"a\0b", PREVIEW_LIMIT, 3), FilePreview::Binary { bytes: 3 });
    }

    #[test]
    fn preview_keeps_the_valid_prefix_when_a_multibyte_char_is_cut() {
        let preview = preview_bytes(b"a\xc3\xb1", 2, 3);
        assert_eq!(preview, FilePreview::Text { text: "a".to_owned(), truncated: true });
    }

    #[test]
    fn entries_sort_directories_first_then_by_name() {
        let mut entries = vec![
            entry("zeta", false, 1),
            entry("Alpha", false, 1),
            entry("gamma", true, 0),
            entry("beta", true, 0),
        ];

        sort_entries(&mut entries);
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["beta", "gamma", "Alpha", "zeta"]);
    }

    #[test]
    fn remote_input_rejects_empty_dotdot_and_nul() {
        assert!(validate_remote_input("").is_err());
        assert!(validate_remote_input("   ").is_err());
        assert!(validate_remote_input("/home/../etc").is_err());
        assert!(validate_remote_input("..\\etc").is_err());
        assert!(validate_remote_input("a\0b").is_err());
        assert!(validate_remote_input("/home/usuario").is_ok());
    }

    #[test]
    fn entry_name_rejects_separators_and_dots() {
        assert!(validate_entry_name("").is_err());
        assert!(validate_entry_name("  ").is_err());
        assert!(validate_entry_name(".").is_err());
        assert!(validate_entry_name("..").is_err());
        assert!(validate_entry_name("a/b").is_err());
        assert!(validate_entry_name("a\\b").is_err());
        assert!(validate_entry_name("a\0b").is_err());
        assert!(validate_entry_name("documento.txt").is_ok());
    }

    #[test]
    fn safe_file_name_trims_but_rejects_escapes() {
        assert_eq!(safe_file_name(" nota.txt "), Some("nota.txt".to_owned()));
        assert_eq!(safe_file_name("../secreto"), None);
        assert_eq!(safe_file_name(".."), None);
    }

    #[test]
    fn missing_timestamp_has_a_placeholder() {
        assert_eq!(format_modified(None), "—");
    }
}
