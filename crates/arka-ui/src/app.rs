use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

use arka_application::{
    ActiveForward, Application, CollectMetrics, ConnectHost, CreateProfile, DeleteHost,
    DeleteProfile, DeleteSnippet, DuplicateHost, ExportVault, ForwardHandle, ForwardList,
    ForwardRule, ForwardStart, ForwardStop, GetKnownHostKeys, GetProfile, GitBranch, GitBranches,
    GitCheckout, GitCommit, GitDiff, GitFileChange, GitStage, GitStatus, GitSubmodule,
    GitSubmoduleUpdate, GitSubmodules, GitUnstage, GitWorktree, GitWorktreeAdd, GitWorktreeRemove,
    GitWorktrees, HostView, ImportSshConfig, ImportVault, InspectRemoteWorkspace, InspectWorkspace,
    ListHosts, ListProfiles, ListSnippets, OpenLocalTerminal, ProfileView, SaveProfile,
    SetActiveProfile, SetFavoriteHost, SnippetView, UpdateHost, UpdateProfileAvatar,
    WriteToSession,
};
use arka_domain::profile::{ProfileDocument, MAX_AVATAR_BYTES, PROFILE_DOCUMENT_VERSION};
use arka_domain::{
    AlertThresholds, AuthMethod, HostId, ProfileId, ServerMetrics, SnippetId, WorkspaceContext,
};
use arka_infrastructure::profile_sync::{decrypt_profile_sync, encrypt_profile_sync};
use arka_infrastructure::updater::{
    check_for_update, current_target, download_artifact, UpdateArtifact, UpdateCheck,
    UpdateManifest,
};
use arka_infrastructure::{
    AuthPromptHandle, AuthPromptRequest, HostKeyDecision, HostKeyPromptRequest, HostKeyStatus,
    Zeroizing, AUTH_PROMPT_TIMEOUT,
};
use eframe::CreationContext;
use egui::{
    Align, Align2, Color32, Frame, Key, Layout, Modifiers, RichText, Sense, Stroke, Ui, Vec2,
};

use crate::i18n::t;
use crate::{
    forms::{
        jump_candidates, jump_chain_preview, jump_cycle_error, AuthKind, HostDraft, ProfileDraft,
        QuickConnectDraft, SnippetDraft,
    },
    i18n::{self, Lang},
    sftp_panel::SftpPanel,
    shortcuts::Shortcut,
    terminal::{
        format_latency, key_info_summary, key_info_tooltip, latency_color, SessionTab, TabStatus,
    },
    theme,
};

/// Application shell: sidebar, chat-first terminals, metrics and git context.
pub struct ArkaApp {
    application: Arc<Application>,
    data_dir: PathBuf,
    theme: theme::Theme,
    startup_warnings: Vec<String>,
    host_key_prompts: Receiver<HostKeyPromptRequest>,
    pending_host_key: Option<HostKeyPromptRequest>,
    /// Pending keyboard-interactive challenges (ARK-225).
    auth_prompts: Receiver<AuthPromptRequest>,
    auth_prompt_handle: AuthPromptHandle,
    pending_auth: Option<AuthPromptState>,
    profile: Option<ProfileView>,
    /// Every saved profile and the active one (ARK-405).
    profiles: Vec<ProfileView>,
    active_profile: Option<ProfileId>,
    gravatar: GravatarCache,
    profile_sync: Option<ProfileSyncPanel>,
    update_url: Option<String>,
    update_key: Option<String>,
    update: Option<UpdatePanel>,
    voice_command: Option<String>,
    voice: Option<VoiceState>,
    pending_profile_delete: Option<ProfileView>,
    profile_create_pending: bool,
    onboarding: Option<ProfileDraft>,
    profile_editor: Option<ProfileDraft>,
    /// Validation announcement shown inside the profile modal (ARK-411).
    profile_avatar_error: Option<String>,
    /// Requests keyboard focus on the name field the next time the modal opens.
    profile_focus_pending: bool,
    /// Imported profile waiting for the user to confirm replacing the current one.
    profile_import_pending: Option<ProfileDocument>,
    /// UI-only state for «Repetir onboarding» (ARK-410).
    onboarding_reset: OnboardingReset,
    hosts: Vec<HostView>,
    host_search: String,
    /// Sidebar group branch filter (ARK-103).
    host_group_filter: GroupFilter,
    /// Bulk selection mode and the ids marked in it (ARK-107).
    selecting: bool,
    selected_hosts: BTreeSet<String>,
    pending_bulk_delete: bool,
    bulk_move_open: bool,
    bulk_group: String,
    draft: Option<HostDraft>,
    pending_delete: Option<HostView>,
    quick: Option<QuickConnectDraft>,
    snippets: Vec<SnippetView>,
    snippet_draft: Option<SnippetDraft>,
    pending_snippet_delete: Option<SnippetView>,
    snippet_prompt: Option<SnippetPrompt>,
    tabs: Vec<SessionTab>,
    active: Option<usize>,
    pane: PaneLayout,
    focus: PaneFocus,
    git: GitPanel,
    changes: Option<ChangesPanel>,
    /// Last known git state per saved host (ARK-609). Filled from the git panel
    /// result of the inspected target; memory-only, never persisted.
    host_git: HashMap<String, HostGitSummary>,
    /// Last known CPU/RAM per saved host (ARK-308). Filled from each tab's
    /// latest metrics sample; memory-only, never persisted.
    host_metrics: HashMap<String, HostMetricsSummary>,
    /// Effective metrics interval resolved from `config.json` (ARK-306).
    metrics_interval_seconds: u64,
    language: Lang,
    sftp: Option<SftpPanel>,
    forwards: Option<ForwardsPanel>,
    /// Metrics-only view for exec-only hosts (ARK-313).
    exec_only: Option<ExecOnlyPanel>,
    /// Multi-host dashboard modal (ARK-312).
    dashboard: bool,
    /// Broadcast composer and tab selection (ARK-223).
    broadcast: Option<BroadcastState>,
    palette: Option<PaletteState>,
    /// Last snapshot written to `tabs.json`, to avoid rewriting every frame.
    last_tabs_snapshot: String,
    toast: Option<Toast>,
}

struct Toast {
    text: String,
    error: bool,
    born: Instant,
}

/// Ephemeral state of the broadcast modal (ARK-223). No tab starts selected:
/// sending input to several shells must always be deliberate.
#[derive(Debug, Default)]
struct BroadcastState {
    selected: BTreeSet<usize>,
    command: String,
}

/// One keyboard-interactive challenge waiting for the user (ARK-225).
///
/// Answers live in [`Zeroizing`] buffers so the secret is wiped when the modal
/// closes; the request itself never carries any answer.
struct AuthPromptState {
    request: AuthPromptRequest,
    answers: Vec<Zeroizing<String>>,
    opened: Instant,
}

impl AuthPromptState {
    fn new(request: AuthPromptRequest) -> Self {
        let answers = request.prompts.iter().map(|_| Zeroizing::new(String::new())).collect();
        Self { request, answers, opened: Instant::now() }
    }

    fn id(&self) -> u64 {
        self.request.id
    }

    /// Hands the answers out, leaving one empty buffer per field behind.
    fn take_answers(&mut self) -> Vec<Zeroizing<String>> {
        std::mem::take(&mut self.answers)
    }

    /// True once the transport-side answer window has elapsed, so the UI must
    /// cancel instead of answering a challenge nobody waits for anymore.
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) >= AUTH_PROMPT_TIMEOUT
    }
}

/// Modal state for one host's TCP forwards (ARK-110).
struct ForwardsPanel {
    host_id: HostId,
    host_name: String,
    rules: Vec<ActiveForward>,
    remote: bool,
    bind_port: String,
    target_host: String,
    target_port: String,
    error: Option<String>,
}

/// External speech-to-text request (ARK-515).
struct VoiceState {
    rx: Option<Receiver<Result<String, String>>>,
    deadline: Instant,
}

/// Splits a configured transcription command into program and arguments.
fn voice_words(command: &str) -> Option<(String, Vec<String>)> {
    let mut words = command.split_whitespace();
    let program = words.next()?.to_owned();
    Some((program, words.map(str::to_owned).collect()))
}

/// Signed update check state (ARK-804).
#[derive(Default)]
struct UpdatePanel {
    status: Option<String>,
    manifest: Option<UpdateManifest>,
    artifact: Option<UpdateArtifact>,
    downloaded: Option<String>,
    error: Option<String>,
    rx: Option<Receiver<UpdateMessage>>,
}

enum UpdateMessage {
    Check(Result<UpdateCheck, String>),
    Downloaded(Result<PathBuf, String>),
}

/// File-based encrypted profile sync (ARK-407).
#[derive(Default)]
struct ProfileSyncPanel {
    path: String,
    passphrase: String,
    error: Option<String>,
}

/// UI-only state for reopening the onboarding flow from the profile editor
/// (ARK-410). It never touches the stored profile: the existing data stays
/// until the user finishes the assistant again.
#[derive(Debug, Default)]
struct OnboardingReset {
    requested: bool,
}

impl OnboardingReset {
    fn request(&mut self) {
        self.requested = true;
    }

    fn take(&mut self) -> bool {
        std::mem::take(&mut self.requested)
    }

    /// Reopens the assistant prefilled with the saved profile, keeping
    /// `editing = false` and returning to the first step.
    fn reopen(profile: &ProfileView) -> ProfileDraft {
        let mut draft = ProfileDraft::from_view(profile);
        draft.editing = false;
        draft.step = 0;
        draft
    }
}

struct SnippetPrompt {
    snippet: SnippetView,
    vars: Vec<String>,
    values: Vec<String>,
}

/// Sections of the «Cambios» modal (ARK-602/606/607).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ChangesTab {
    #[default]
    Files,
    Worktrees,
    Submodules,
}

struct ChangesPanel {
    root: String,
    tab: ChangesTab,
    files: Vec<GitFileChange>,
    selected: Option<String>,
    diff: String,
    message: String,
    branches: Vec<GitBranch>,
    selected_branch: Option<String>,
    new_branch: String,
    worktrees: Vec<GitWorktree>,
    submodules: Vec<GitSubmodule>,
    add_path: String,
    add_branch: String,
    add_create: bool,
    remove_candidate: Option<String>,
    remove_force: bool,
    submodule_init: bool,
    submodule_recursive: bool,
    error: Option<String>,
}

/// Metrics-only view for a host that never opens a shell (ARK-313).
struct ExecOnlyPanel {
    host_id: HostId,
    host_name: String,
    metrics: Option<ServerMetrics>,
    error: Option<String>,
}

/// Sorts dashboard rows by CPU (desc), hosts without samples last (ARK-312).
fn dashboard_rows(
    hosts: &[HostView],
    metrics: &HashMap<String, HostMetricsSummary>,
) -> Vec<(HostView, Option<HostMetricsSummary>)> {
    let mut rows: Vec<(HostView, Option<HostMetricsSummary>)> =
        hosts.iter().map(|host| (host.clone(), metrics.get(&host.id).cloned())).collect();
    rows.sort_by(|(left_host, left), (right_host, right)| match (left, right) {
        (Some(left), Some(right)) => right
            .cpu_percent
            .total_cmp(&left.cpu_percent)
            .then_with(|| left_host.name.cmp(&right_host.name)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => left_host.name.cmp(&right_host.name),
    });
    rows
}

/// Last known git state for one saved host (ARK-609).
///
/// The sidebar never inspects git per host: this cache is filled from the git
/// panel result for the target being inspected (the active tab), so only hosts
/// visited during this session show a chip. It lives in memory and is never
/// persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostGitSummary {
    branch: String,
    dirty: bool,
    root: String,
}

impl HostGitSummary {
    fn from_context(context: &WorkspaceContext) -> Option<Self> {
        let git = context.git()?;
        Some(Self {
            branch: git.branch().to_owned(),
            dirty: git.is_dirty(),
            root: context.path().to_owned(),
        })
    }

    /// Branch name plus a `*` marker while the working copy has changes.
    fn chip_label(&self) -> String {
        if self.dirty {
            format!("{} *", self.branch)
        } else {
            self.branch.clone()
        }
    }

    fn tooltip(&self) -> String {
        let state = if self.dirty { "con cambios sin commitear" } else { "limpio" };
        format!("Último git conocido de este host: {} ({state})", self.root)
    }
}

/// Last known CPU/RAM sample for one saved host (ARK-308).
///
/// Filled from the metrics of any open tab of that host, so the sidebar never
/// polls on its own. It lives in memory and is never persisted.
#[derive(Debug, Clone, Copy, PartialEq)]
struct HostMetricsSummary {
    cpu_percent: f32,
    memory_percent: f32,
}

impl HostMetricsSummary {
    fn from_metrics(metrics: &ServerMetrics) -> Self {
        Self { cpu_percent: metrics.cpu_percent(), memory_percent: metrics.memory_percent() }
    }

    fn cpu_label(&self) -> String {
        format!("CPU {:.0}%", self.cpu_percent)
    }

    fn ram_label(&self) -> String {
        format!("RAM {:.0}%", self.memory_percent)
    }

    fn tooltip(&self) -> String {
        format!(
            "Últimas métricas conocidas de este host: CPU {:.0}% · RAM {:.0}%",
            self.cpu_percent, self.memory_percent
        )
    }
}

/// Spanish label for the configured metrics poll interval (ARK-306).
#[must_use]
fn metrics_interval_label(seconds: u64) -> String {
    format!("Sondeo cada {seconds} s")
}

/// Validated payload of the «Añadir worktree» form.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorktreeRequest {
    path: String,
    branch: Option<String>,
}

/// Shortens a git object id to the seven-character prefix git prints.
fn short_commit(commit: &str) -> String {
    commit.trim().chars().take(7).collect()
}

/// Human-readable row for a worktree: path, branch (or detached short head)
/// and a «principal» marker for the repository's main worktree.
fn worktree_row(worktree: &GitWorktree) -> String {
    let reference = match worktree.branch.as_deref().map(str::trim) {
        Some(branch) if !branch.is_empty() => branch.to_owned(),
        _ => match worktree.head.as_deref().map(short_commit) {
            Some(head) if !head.is_empty() => format!("detached {head}"),
            _ => "detached".to_owned(),
        },
    };
    if worktree.is_main {
        format!("{} · {reference} · principal", worktree.path)
    } else {
        format!("{} · {reference}", worktree.path)
    }
}

/// Spanish status label for a submodule (ARK-607).
fn submodule_status_label(submodule: &GitSubmodule) -> &'static str {
    if submodule.initialized {
        "inicializado"
    } else {
        "pendiente"
    }
}

/// Validates the add-worktree form before touching git.
///
/// A NUL byte cannot travel through `Command::arg`, so it is rejected here
/// instead of failing later with an opaque OS error. Editing an existing
/// branch is optional, but creating one needs a name.
fn validate_worktree_form(
    path: &str,
    branch: &str,
    create_branch: bool,
) -> Result<WorktreeRequest, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("La ruta del worktree no puede estar vacía.".to_owned());
    }
    if path.contains('\0') {
        return Err("La ruta del worktree no puede contener NUL.".to_owned());
    }
    let branch = branch.trim();
    if branch.contains('\0') {
        return Err("La rama no puede contener NUL.".to_owned());
    }
    let branch = if branch.is_empty() { None } else { Some(branch.to_owned()) };
    if create_branch && branch.is_none() {
        return Err("Hay que indicar la rama del worktree nuevo.".to_owned());
    }
    Ok(WorktreeRequest { path: path.to_owned(), branch })
}

/// Ephemeral state of the command palette (ARK-511).
struct PaletteState {
    query: String,
    selected: usize,
    focus_requested: bool,
}

/// One runnable command offered by the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaletteAction {
    NewLocal,
    ConnectHost { id: String, label: String },
    OpenFiles,
    OpenFilesFor { id: String, label: String },
    Forwards,
    ForwardsFor { id: String, label: String },
    Search,
    SplitRight,
    SplitDown,
    CloseTab,
    Profile,
    Appearance,
    RefreshGit,
    OpenChanges,
    Dashboard,
    Broadcast,
    Voice,
    Tmux,
}

impl PaletteAction {
    fn label(&self) -> String {
        match self {
            Self::NewLocal => "Nueva pestaña local".to_owned(),
            Self::ConnectHost { label, .. } => label.clone(),
            Self::OpenFiles => "Archivos".to_owned(),
            Self::OpenFilesFor { label, .. } => label.clone(),
            Self::Forwards => "Reenvíos de la pestaña activa".to_owned(),
            Self::ForwardsFor { label, .. } => label.clone(),
            Self::Search => "Buscar en la sesión".to_owned(),
            Self::SplitRight => "Dividir a la derecha".to_owned(),
            Self::SplitDown => "Dividir hacia abajo".to_owned(),
            Self::CloseTab => "Cerrar pestaña".to_owned(),
            Self::Profile => "Abrir perfil".to_owned(),
            Self::Appearance => "Configuración de apariencia".to_owned(),
            Self::RefreshGit => "Refrescar git".to_owned(),
            Self::OpenChanges => "Abrir cambios".to_owned(),
            Self::Dashboard => "Dashboard de hosts".to_owned(),
            Self::Voice => "Dictado por voz".to_owned(),
            Self::Tmux => "Nueva pestaña tmux".to_owned(),
            Self::Broadcast => "Broadcast a pestañas".to_owned(),
        }
    }
}

/// Case-insensitive substring filter that keeps the original action order.
fn filter_actions(query: &str, actions: &[PaletteAction]) -> Vec<PaletteAction> {
    let needle = query.trim().to_lowercase();
    actions
        .iter()
        .filter(|action| needle.is_empty() || action.label().to_lowercase().contains(&needle))
        .cloned()
        .collect()
}

/// Selected tabs that can receive a broadcast, plus one Spanish warning per
/// selected tab that cannot because its channel is not connected.
fn broadcast_targets(tabs: &[SessionTab], selected: &BTreeSet<usize>) -> (Vec<usize>, Vec<String>) {
    let mut targets = Vec::new();
    let mut warnings = Vec::new();
    for index in selected {
        let Some(tab) = tabs.get(*index) else {
            continue;
        };
        if tab.status == TabStatus::Connected {
            targets.push(*index);
        } else {
            warnings.push(format!(
                "«{}» está {}; no recibirá el comando.",
                tab.title,
                tab.status.label()
            ));
        }
    }
    (targets, warnings)
}

/// Normalizes a broadcast command to exactly one trailing carriage return.
/// Blank commands yield `None`; internal newlines are left untouched because
/// the user may deliberately broadcast a multi-line command.
fn broadcast_payload(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let command = trimmed.trim_end_matches(['\r', '\n']);
    (!command.is_empty()).then(|| format!("{command}\r"))
}

/// Joins the dropped files that can be safely pasted into a shell composer.
///
/// Paths are shell-quoted with single quotes when needed, non-UTF8 or
/// control-character paths are rejected, and the result is capped by count and
/// byte length. This only inserts local paths: no upload happens.
fn attachment_insertion(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .filter_map(|path| attachment_token(path))
        .take(MAX_ATTACHMENTS)
        .collect::<Vec<_>>()
        .join(" ")
}

fn attachment_token(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.is_empty() || text.len() > MAX_ATTACHMENT_PATH_LEN {
        return None;
    }
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(shell_quote(text))
}

/// Quotes a path only when the shell would otherwise split or interpret it.
fn shell_quote(text: &str) -> String {
    if !text.chars().any(needs_shell_quoting) {
        return text.to_owned();
    }
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn needs_shell_quoting(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '\'' | '"'
                | '\\'
                | '$'
                | '`'
                | '!'
                | '&'
                | ';'
                | '|'
                | '<'
                | '>'
                | '('
                | ')'
                | '*'
                | '?'
                | '['
                | ']'
                | '{'
                | '}'
                | '#'
                | '~'
        )
}

/// What the git panel should inspect: a local path or a remote working copy.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GitTarget {
    Local(String),
    Remote { host_id: HostId, path: String },
}

impl GitTarget {
    fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }
}

#[derive(Default)]
struct GitPanel {
    target: Option<GitTarget>,
    context: Option<WorkspaceContext>,
    error: Option<String>,
    rx: Option<Receiver<Result<WorkspaceContext, String>>>,
    pending: bool,
}

impl GitPanel {
    /// Points the panel at `target`, dropping any previous result or in-flight
    /// inspection when the target changes.
    ///
    /// Clearing the context is what keeps a remote tab from ever showing the
    /// local repo (and vice versa): a stale worker cannot write into the new
    /// target because its receiver is dropped here.
    fn adopt_target(&mut self, target: &GitTarget) -> bool {
        if self.target.as_ref() == Some(target) {
            return false;
        }
        self.target = Some(target.clone());
        self.context = None;
        self.error = None;
        self.rx = None;
        self.pending = false;
        true
    }

    fn should_start(&self, target: &GitTarget, force: bool) -> bool {
        if self.pending {
            return false;
        }
        force
            || self.target.as_ref() != Some(target)
            || (self.context.is_none() && self.error.is_none())
    }

    fn refresh(&mut self, application: &Arc<Application>, target: GitTarget, force: bool) {
        self.adopt_target(&target);
        if !self.should_start(&target, force) {
            return;
        }
        self.pending = true;
        self.error = None;
        let application = Arc::clone(application);
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = match target {
                GitTarget::Local(path) => application.dispatch(InspectWorkspace { path }),
                GitTarget::Remote { host_id, path } => {
                    application.dispatch(InspectRemoteWorkspace { host_id, path })
                }
            }
            .map_err(|error| error.to_string());
            let _ = sender.send(result);
        });
        self.rx = Some(receiver);
    }

    /// Polls the in-flight inspection and reports whether it produced a new
    /// result, so the caller can cache it for the host card (ARK-609).
    fn poll(&mut self, ctx: &egui::Context) -> bool {
        let Some(receiver) = self.rx.take() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(Ok(context)) => {
                self.context = Some(context);
                self.error = None;
                self.pending = false;
                ctx.request_repaint();
                true
            }
            Ok(Err(error)) => {
                self.context = None;
                self.error = Some(error);
                self.pending = false;
                ctx.request_repaint();
                false
            }
            Err(TryRecvError::Empty) => {
                self.rx = Some(receiver);
                false
            }
            Err(TryRecvError::Disconnected) => {
                self.pending = false;
                self.error = Some("la detección de git terminó inesperadamente".into());
                false
            }
        }
    }
}

/// Target of the panel when no tab is selected.
fn local_git_target(cwd: Option<&Path>) -> Option<GitTarget> {
    cwd.map(|path| path.display().to_string())
        .or_else(|| std::env::current_dir().ok().map(|path| path.display().to_string()))
        .map(GitTarget::Local)
}

/// Resolves the external editor command for `root` (ARK-610).
///
/// `$VISUAL` wins over `$EDITOR`; `code` is the final fallback. The value is
/// split on whitespace and passed as separate arguments (never through a
/// shell), so a repository path with spaces or `$` stays literal.
fn editor_command(
    env_visual: Option<&str>,
    env_editor: Option<&str>,
    root: &str,
) -> (String, Vec<String>) {
    let configured = [env_visual, env_editor]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or("code");

    let mut words = configured.split_whitespace();
    let program = words.next().unwrap_or("code").to_owned();
    let mut args: Vec<String> = words.map(str::to_owned).collect();
    args.push(root.to_owned());
    (program, args)
}

/// Target of a session tab.
///
/// A remote shell without OSC 7 shell integration has no known cwd, so the
/// path falls back to `.`. The remote inspector runs `git -C .` inside the exec
/// session, which resolves to that user's home directory.
fn tab_git_target(tab: &SessionTab) -> Option<GitTarget> {
    let cwd = tab.cwd.as_ref().map(|path| path.display().to_string());
    match tab.host_id {
        Some(host_id) => {
            Some(GitTarget::Remote { host_id, path: cwd.unwrap_or_else(|| ".".to_owned()) })
        }
        None => local_git_target(tab.cwd.as_deref()),
    }
}

/// Where the secondary pane goes when the workspace is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitKind {
    /// Secondary pane to the right of the primary (side by side).
    Right,
    /// Secondary pane below the primary (stacked).
    Down,
}

/// Split-pane layout for the workspace (ARK-206).
///
/// The workspace holds **at most two** panes. The *primary* pane always shows
/// the active tab (`ArkaApp::active`); the *secondary* pane shows one other tab,
/// stored by index. Because the model is built on tab indices, every removal or
/// reorder must be remapped through [`PaneLayout::after_removal`] and
/// [`PaneLayout::after_move`] so the secondary keeps showing the same tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PaneLayout {
    #[default]
    Single,
    /// Secondary pane to the right of the primary (side by side).
    Horizontal { secondary: usize },
    /// Secondary pane below the primary (stacked).
    Vertical { secondary: usize },
}

impl PaneLayout {
    /// Tab index shown in the secondary pane, if the workspace is split.
    fn secondary(self) -> Option<usize> {
        match self {
            Self::Single => None,
            Self::Horizontal { secondary } | Self::Vertical { secondary } => Some(secondary),
        }
    }

    /// Builds a split when `candidate` is a valid tab that is not `active`.
    fn split(kind: SplitKind, active: usize, candidate: usize, tabs: usize) -> Option<Self> {
        if active >= tabs || candidate >= tabs || candidate == active {
            return None;
        }
        Some(match kind {
            SplitKind::Right => Self::Horizontal { secondary: candidate },
            SplitKind::Down => Self::Vertical { secondary: candidate },
        })
    }

    fn collapse(self) -> Self {
        Self::Single
    }

    /// Replaces the secondary tab while keeping the current orientation.
    fn with_secondary(self, secondary: usize) -> Self {
        match self {
            Self::Single => Self::Single,
            Self::Horizontal { .. } => Self::Horizontal { secondary },
            Self::Vertical { .. } => Self::Vertical { secondary },
        }
    }

    /// Keeps the secondary valid after `removed` was deleted, leaving `len` tabs.
    ///
    /// The split collapses when the secondary itself disappears, when fewer than
    /// two tabs remain, or when the surviving primary would point at the same
    /// tab (a split must never show one tab twice).
    fn after_removal(self, removed: usize, active: Option<usize>, len: usize) -> Self {
        let Some(secondary) = self.secondary() else {
            return Self::Single;
        };
        if secondary == removed || len < 2 {
            return Self::Single;
        }
        let secondary = if secondary > removed { secondary - 1 } else { secondary };
        if secondary >= len || Some(secondary) == active {
            return Self::Single;
        }
        self.with_secondary(secondary)
    }

    /// Keeps the secondary valid after the tab at `from` moved to `to`.
    fn after_move(self, from: usize, to: usize) -> Self {
        match self.secondary() {
            Some(secondary) => self.with_secondary(remap_index(secondary, from, to)),
            None => Self::Single,
        }
    }
}

/// Which pane received the last click; input and snippet insertion follow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PaneFocus {
    #[default]
    Primary,
    Secondary,
}

/// Index of `index` after the element at `from` is moved to `to`.
fn remap_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < to && index > from && index <= to {
        index - 1
    } else if to < from && index >= to && index < from {
        index + 1
    } else {
        index
    }
}

/// Moves `from` to `to` in place. Returns `false` when the move is a no-op or
/// any index is out of bounds.
fn move_tab<T>(tabs: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from == to || from >= tabs.len() || to >= tabs.len() {
        return false;
    }
    let tab = tabs.remove(from);
    tabs.insert(to, tab);
    true
}

/// File that remembers the open tabs between runs (ARK-208).
const TABS_FILE: &str = "tabs.json";
/// Opening more shells than this at startup would be hostile, so restore caps.
const MAX_RESTORE_TABS: usize = 20;
/// A drop of more files than this is truncated instead of flooding the composer.
const MAX_ATTACHMENTS: usize = 20;
/// Paths longer than this are rejected: they are almost always mistakes.
const MAX_ATTACHMENT_PATH_LEN: usize = 4096;
/// Inserted by «Adjuntar» so the user sees the expected shape of a dropped path.
const ATTACHMENT_PLACEHOLDER: &str = "ruta/al/archivo";
/// Gravatar fetches are best-effort and must never stall the UI thread.
const GRAVATAR_TIMEOUT: Duration = Duration::from_secs(5);
/// Side of the square avatar produced by «Recortar cuadrado».
const CROP_SIDE: u32 = 256;

/// Minimal, secret-free description of a tab for `tabs.json`.
///
/// Only the host id (when remote) and the title are stored: never passwords,
/// keys, environment or the remote working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TabSnapshot {
    host_id: Option<String>,
    title: String,
    local: bool,
}

impl TabSnapshot {
    fn from_tab(tab: &SessionTab) -> Self {
        let host_id = tab.host_id.map(|id| id.to_string());
        Self { local: host_id.is_none(), host_id, title: tab.title.clone() }
    }

    fn render_line(&self) -> String {
        let title = self.title.replace(['\r', '\n'], " ");
        match &self.host_id {
            Some(host_id) => format!("tab=host|{host_id}|{title}\n"),
            None => format!("tab=local|{title}\n"),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let value = line.strip_prefix("tab=")?;
        let mut parts = value.splitn(3, '|');
        match parts.next()?.trim() {
            "local" => Some(Self {
                host_id: None,
                local: true,
                title: parts.next().unwrap_or_default().trim().to_owned(),
            }),
            "host" => {
                let host_id = parts.next()?.trim();
                if host_id.is_empty() {
                    return None;
                }
                Some(Self {
                    host_id: Some(host_id.to_owned()),
                    local: false,
                    title: parts.next().unwrap_or_default().trim().to_owned(),
                })
            }
            _ => None,
        }
    }
}

fn snapshot_tabs(tabs: &[SessionTab]) -> Vec<TabSnapshot> {
    tabs.iter().take(MAX_RESTORE_TABS).map(TabSnapshot::from_tab).collect()
}

fn render_tab_snapshot(snapshots: &[TabSnapshot]) -> String {
    snapshots.iter().map(TabSnapshot::render_line).collect()
}

/// Parses a snapshot, ignoring damaged lines and stopping at the restore cap.
fn parse_tabs(text: &str) -> Vec<TabSnapshot> {
    text.lines().filter_map(TabSnapshot::parse).take(MAX_RESTORE_TABS).collect()
}

/// Reads `<data_dir>/tabs.json`; a missing or unreadable file means "no tabs".
fn load_tabs(data_dir: &Path) -> Vec<TabSnapshot> {
    std::fs::read_to_string(data_dir.join(TABS_FILE))
        .map_or_else(|_| Vec::new(), |text| parse_tabs(&text))
}

fn save_tabs(data_dir: &Path, snapshots: &[TabSnapshot]) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(data_dir.join(TABS_FILE), render_tab_snapshot(snapshots))
}

/// What startup should reopen for one saved tab.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RestoreTarget {
    Local,
    Remote(HostId),
}

/// Resolves saved tabs against the current host list.
///
/// Unknown or malformed hosts are skipped with a Spanish warning instead of
/// aborting the whole restore.
fn plan_restore(
    snapshots: &[TabSnapshot],
    hosts: &[HostView],
) -> (Vec<RestoreTarget>, Vec<String>) {
    let mut targets = Vec::new();
    let mut warnings = Vec::new();
    for snapshot in snapshots.iter().take(MAX_RESTORE_TABS) {
        if snapshot.local {
            targets.push(RestoreTarget::Local);
            continue;
        }
        let Some(raw) = snapshot.host_id.as_deref() else {
            warnings.push(format!("No se pudo restaurar «{}»: falta el host.", snapshot.title));
            continue;
        };
        let Ok(host_id) = raw.parse::<HostId>() else {
            warnings.push(format!(
                "No se pudo restaurar «{}»: identificador de host inválido.",
                snapshot.title
            ));
            continue;
        };
        if hosts.iter().any(|host| host.id.parse::<HostId>().ok() == Some(host_id)) {
            targets.push(RestoreTarget::Remote(host_id));
        } else {
            warnings
                .push(format!("No se pudo restaurar «{}»: el host ya no existe.", snapshot.title));
        }
    }
    (targets, warnings)
}

// ---------------------------------------------------------------------------
// Sidebar groups (ARK-103)
// ---------------------------------------------------------------------------

/// Deepest group level rendered in the sidebar. A stored `A/B/C/D` keeps its
/// original string; only the first three segments are read as a hierarchy.
const MAX_GROUP_DEPTH: usize = 3;

/// One node of the collapsible sidebar tree.
///
/// `path` holds the split segments of the stored group string (see
/// [`group_segments`]); the empty path is the «Sin grupo» bucket. Hosts keep
/// the order they were received in, so the caller decides whether that is
/// favorites-first or relevance order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupNode {
    path: Vec<String>,
    depth: usize,
    /// Hosts in this subtree: own hosts plus every descendant.
    count: usize,
    hosts: Vec<HostView>,
    children: Vec<GroupNode>,
}

impl GroupNode {
    /// Last path segment, or «Sin grupo» for the ungrouped bucket.
    fn label(&self) -> &str {
        self.path.last().map_or("Sin grupo", String::as_str)
    }

    /// Stable key for the collapsing state and the filter selection.
    fn key(&self) -> String {
        self.path.join("/")
    }
}

/// Splits a stored group into at most [`MAX_GROUP_DEPTH`] trimmed segments.
///
/// `None`, blank names and stray slashes (`A//B/`) collapse to the ungrouped
/// bucket, and the stored string is never rewritten.
fn group_segments(group: Option<&str>) -> Vec<String> {
    group
        .unwrap_or_default()
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .take(MAX_GROUP_DEPTH)
        .map(str::to_owned)
        .collect()
}

/// Sidebar branch filter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum GroupFilter {
    /// Every host, grouped or not.
    #[default]
    All,
    /// Only hosts without a group.
    Ungrouped,
    /// A branch: its hosts and every descendant.
    Path(String),
}

impl GroupFilter {
    /// Whether a host whose stored group is `group` belongs to the filter.
    fn matches(&self, group: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Ungrouped => group_segments(group).is_empty(),
            Self::Path(path) => {
                let branch = group_segments(Some(path));
                let host = group_segments(group);
                !branch.is_empty()
                    && host.len() >= branch.len()
                    && host[..branch.len()] == branch[..]
            }
        }
    }

    fn label(&self) -> String {
        match self {
            Self::All => "Todos los grupos".to_owned(),
            Self::Ungrouped => "Sin grupo".to_owned(),
            Self::Path(path) => path.clone(),
        }
    }
}

/// Builds the group tree, preserving the order of `hosts` inside each node.
///
/// Named groups are ordered alphabetically (case-insensitive) and «Sin grupo»
/// always comes last.
fn group_tree(hosts: &[HostView]) -> Vec<GroupNode> {
    let mut buckets: Vec<(Vec<String>, Vec<HostView>)> = Vec::new();
    for host in hosts {
        let segments = group_segments(host.group.as_deref());
        match buckets.iter_mut().find(|(path, _)| *path == segments) {
            Some((_, bucket)) => bucket.push(host.clone()),
            None => buckets.push((segments, vec![host.clone()])),
        }
    }

    let mut roots = build_group_level(&buckets, 0, &[]);
    if let Some((_, ungrouped)) = buckets.iter().find(|(path, _)| path.is_empty()) {
        roots.push(GroupNode {
            path: Vec::new(),
            depth: 0,
            count: ungrouped.len(),
            hosts: ungrouped.clone(),
            children: Vec::new(),
        });
    }
    roots
}

/// Materialises one tree level from the flat `buckets` list.
fn build_group_level(
    buckets: &[(Vec<String>, Vec<HostView>)],
    depth: usize,
    prefix: &[String],
) -> Vec<GroupNode> {
    let mut labels: Vec<String> = buckets
        .iter()
        .filter(|(path, _)| path.len() > depth && path[..depth] == prefix[..])
        .map(|(path, _)| path[depth].clone())
        .collect();
    labels.sort_by_key(|label| label.to_lowercase());
    labels.dedup();

    labels
        .into_iter()
        .map(|label| {
            let mut path = prefix.to_vec();
            path.push(label);
            let hosts = buckets
                .iter()
                .find(|(bucket, _)| *bucket == path)
                .map(|(_, hosts)| hosts.clone())
                .unwrap_or_default();
            let children = build_group_level(buckets, depth + 1, &path);
            let count = hosts.len() + children.iter().map(|child| child.count).sum::<usize>();
            GroupNode { path, depth, count, hosts, children }
        })
        .collect()
}

/// Every group branch offered by the sidebar combo: all, each path, «Sin grupo».
fn group_filter_choices(hosts: &[HostView]) -> Vec<GroupFilter> {
    let mut choices = vec![GroupFilter::All];
    let mut paths = Vec::new();
    collect_group_paths(&group_tree(hosts), &mut paths);
    choices.extend(paths.into_iter().map(|path| GroupFilter::Path(path.join("/"))));
    if hosts.iter().any(|host| group_segments(host.group.as_deref()).is_empty()) {
        choices.push(GroupFilter::Ungrouped);
    }
    choices
}

fn collect_group_paths(nodes: &[GroupNode], out: &mut Vec<Vec<String>>) {
    for node in nodes {
        if !node.path.is_empty() {
            out.push(node.path.clone());
        }
        collect_group_paths(&node.children, out);
    }
}

/// A tree made only of «Sin grupo» is painted as a flat list.
fn should_flatten(tree: &[GroupNode]) -> bool {
    matches!(tree, [node] if node.path.is_empty())
}

// ---------------------------------------------------------------------------
// Fuzzy host search (ARK-114)
// ---------------------------------------------------------------------------

/// Best fuzzy match of `query` against a host, plus the field that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostMatch {
    score: u32,
    reason: String,
}

/// A host that survived the filter, with its score and match reason.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RankedHost {
    host: HostView,
    score: u32,
    reason: Option<String>,
}

/// Scores `query` against `text`.
///
/// Tiers, best to worst: exact, prefix, substring (penalised by position) and
/// subsequence (penalised by skipped characters). `None` means no match.
fn fuzzy_score(query: &str, text: &str) -> Option<u32> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(0);
    }
    let text = text.to_lowercase();
    if text.is_empty() {
        return None;
    }
    if text == query {
        return Some(1_000);
    }
    if text.starts_with(&query) {
        return Some(900);
    }
    if let Some(position) = text.find(&query) {
        return Some(800u32.saturating_sub(position as u32));
    }

    let mut remaining = query.chars().peekable();
    let mut gaps = 0u32;
    for character in text.chars() {
        if remaining.peek().is_none() {
            break;
        }
        if remaining.peek() == Some(&character) {
            remaining.next();
        } else {
            gaps += 1;
        }
    }
    if remaining.peek().is_some() {
        return None;
    }
    Some(500u32.saturating_sub(gaps.min(400)))
}

/// Best match across name, hostname, tags and group, explaining the winner.
fn best_host_match(query: &str, host: &HostView) -> Option<HostMatch> {
    let mut best: Option<HostMatch> = None;
    let mut consider = |score: Option<u32>, reason: String| {
        if let Some(score) = score {
            if best.as_ref().is_none_or(|current| score > current.score) {
                best = Some(HostMatch { score, reason });
            }
        }
    };
    // Earlier fields win ties, so the name is preferred over a tag.
    consider(fuzzy_score(query, &host.name), "nombre".to_owned());
    consider(fuzzy_score(query, &host.hostname), "hostname".to_owned());
    for tag in &host.tags {
        consider(fuzzy_score(query, tag), format!("tag «{tag}»"));
    }
    if let Some(group) = &host.group {
        consider(fuzzy_score(query, group), format!("grupo «{group}»"));
    }
    best
}

/// Filters and ranks hosts. An empty query lists everything, favorites first.
fn rank_hosts(query: &str, hosts: &[HostView]) -> Vec<RankedHost> {
    let needle = query.trim();
    let mut ranked: Vec<RankedHost> = hosts
        .iter()
        .filter_map(|host| {
            if needle.is_empty() {
                return Some(RankedHost { host: host.clone(), score: 0, reason: None });
            }
            best_host_match(needle, host).map(|found| RankedHost {
                host: host.clone(),
                score: found.score,
                reason: Some(found.reason),
            })
        })
        .collect();
    ranked.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| right.host.favorite.cmp(&left.host.favorite))
            .then_with(|| left.host.name.to_lowercase().cmp(&right.host.name.to_lowercase()))
            .then_with(|| left.host.id.cmp(&right.host.id))
    });
    ranked
}

// ---------------------------------------------------------------------------
// Bulk host actions (ARK-107)
// ---------------------------------------------------------------------------

/// Adds or removes `id` from the selection and returns its new state.
fn toggle_selection(selected: &mut BTreeSet<String>, id: &str) -> bool {
    if selected.remove(id) {
        false
    } else {
        selected.insert(id.to_owned());
        true
    }
}

/// Drops selected ids that no longer exist after a reload.
fn prune_selection(selected: &mut BTreeSet<String>, hosts: &[HostView]) {
    selected.retain(|id| hosts.iter().any(|host| &host.id == id));
}

fn hosts_label(count: usize) -> String {
    if count == 1 {
        "1 host".to_owned()
    } else {
        format!("{count} hosts")
    }
}

/// Builds the `UpdateHost` that only changes the group of `host`.
///
/// The password is left untouched (`None` keeps the stored secret) and the
/// endpoint is copied verbatim, so a bulk move never rewrites credentials.
fn update_for_group(host: &HostView, group: Option<&str>) -> Result<UpdateHost, String> {
    let id = host.id.parse::<HostId>().map_err(|_| "Identificador de host inválido.".to_owned())?;
    let auth = match host.auth_kind.as_str() {
        "password" => AuthMethod::Password,
        "private_key" => {
            let path = host.key_path.clone().unwrap_or_default();
            if path.trim().is_empty() {
                return Err("El host no tiene una ruta de clave válida.".to_owned());
            }
            AuthMethod::PrivateKey { path }
        }
        _ => AuthMethod::Agent,
    };
    let jump_host_id = match host.jump_host_id.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(
            raw.parse::<HostId>().map_err(|_| "Identificador de bastión inválido.".to_owned())?,
        ),
        _ => None,
    };
    Ok(UpdateHost {
        id,
        name: host.name.clone(),
        hostname: host.hostname.clone(),
        port: host.port,
        username: host.username.clone(),
        auth,
        tags: host.tags.clone(),
        group: group.map(str::to_owned),
        jump_host_id,
        shell_enabled: host.shell_enabled,
        alert_thresholds: host.alert_thresholds,
        password: None,
    })
}

/// Parses the local-forward form into a validated rule (ARK-110).
///
/// The bind address is fixed to loopback so the UI cannot expose a tunnel to
/// the network by accident; ports must fit in `u16` and the target host cannot
/// be empty or contain NUL bytes.
fn parse_forward_form(
    remote: bool,
    bind_port: &str,
    target_host: &str,
    target_port: &str,
) -> Result<ForwardRule, String> {
    let bind_port = bind_port
        .trim()
        .parse::<u16>()
        .map_err(|_| "El puerto local debe ser un número entre 1 y 65535.".to_owned())?;
    if bind_port == 0 {
        return Err("El puerto local debe ser distinto de 0.".to_owned());
    }
    let target_port = target_port
        .trim()
        .parse::<u16>()
        .map_err(|_| "El puerto de destino debe ser un número entre 1 y 65535.".to_owned())?;
    if target_port == 0 {
        return Err("El puerto de destino debe ser distinto de 0.".to_owned());
    }
    let target_host = target_host.trim();
    if target_host.is_empty() {
        return Err("El host de destino no puede estar vacío.".to_owned());
    }
    if target_host.contains('\0') {
        return Err("El host de destino no puede contener bytes nulos.".to_owned());
    }
    if remote {
        Ok(ForwardRule::Remote {
            bind: "127.0.0.1".to_owned(),
            bind_port,
            target_host: target_host.to_owned(),
            target_port,
        })
    } else {
        Ok(ForwardRule::Local {
            bind: "127.0.0.1".to_owned(),
            bind_port,
            target_host: target_host.to_owned(),
            target_port,
        })
    }
}

/// Message shown for a remote (`-R`) rule, which this build does not support.
const REMOTE_FORWARD_UNSUPPORTED: &str = "El reenvío remoto (-R) no está soportado todavía.";

/// Turns a forwarding error into a Spanish message, calling out `-R` clearly.
fn forward_error_text(error: &str) -> String {
    let lowered = error.to_lowercase();
    if lowered.contains("no soportado") || lowered.contains("unsupported") {
        REMOTE_FORWARD_UNSUPPORTED.to_owned()
    } else {
        format!("No se pudo gestionar el reenvío: {error}")
    }
}

impl ArkaApp {
    pub fn new(cc: &CreationContext<'_>, runtime: arka_infrastructure::ArkaRuntime) -> Self {
        let settings = theme::UiSettings::load(&runtime.data_dir).unwrap_or_default();
        let active_from_settings = settings.active_profile.clone();
        let language = settings.language;
        i18n::set_lang(language);
        let theme = settings.to_theme();
        theme::apply(&cc.egui_ctx, &theme);
        let startup_warnings = runtime.warnings;
        let host_key_prompts = runtime.host_key_prompts;
        let auth_prompts = runtime.auth_prompts;
        let auth_prompt_handle = runtime.auth_prompt_handle;
        let metrics_interval_seconds = runtime.config.metrics_interval_seconds;
        let application = runtime.application;
        let profiles = application.query(ListProfiles).unwrap_or_default();
        let requested = active_from_settings.as_deref().and_then(|id| id.parse::<ProfileId>().ok());
        let mut active_profile =
            requested.filter(|id| profiles.iter().any(|profile| profile.id == id.to_string()));
        if active_profile.is_none() {
            active_profile = profiles.first().and_then(|profile| profile.id.parse().ok());
        }
        if let Some(id) = active_profile {
            let _ = application.dispatch(SetActiveProfile { id });
        }
        let profile = application.query(GetProfile).ok().flatten();
        let hosts = application.query(ListHosts).unwrap_or_default();
        let snippets = application.query(ListSnippets).unwrap_or_default();
        let onboarding = profile.is_none().then(ProfileDraft::onboarding);
        let mut app = Self {
            application,
            data_dir: runtime.data_dir,
            theme,
            startup_warnings,
            host_key_prompts,
            pending_host_key: None,
            auth_prompts,
            auth_prompt_handle,
            pending_auth: None,
            profile,
            profiles,
            active_profile,
            gravatar: GravatarCache::default(),
            profile_sync: None,
            update_url: runtime.config.update_manifest_url.clone(),
            update_key: runtime.config.update_public_key.clone(),
            update: None,
            voice_command: runtime.config.voice_command.clone(),
            voice: None,
            pending_profile_delete: None,
            profile_create_pending: false,
            onboarding,
            profile_editor: None,
            profile_avatar_error: None,
            profile_focus_pending: false,
            profile_import_pending: None,
            onboarding_reset: OnboardingReset::default(),
            hosts,
            host_search: String::new(),
            host_group_filter: GroupFilter::All,
            selecting: false,
            selected_hosts: BTreeSet::new(),
            pending_bulk_delete: false,
            bulk_move_open: false,
            bulk_group: String::new(),
            draft: None,
            pending_delete: None,
            quick: None,
            snippets,
            snippet_draft: None,
            pending_snippet_delete: None,
            snippet_prompt: None,
            tabs: Vec::new(),
            active: None,
            pane: PaneLayout::Single,
            focus: PaneFocus::Primary,
            git: GitPanel::default(),
            changes: None,
            host_git: HashMap::new(),
            host_metrics: HashMap::new(),
            metrics_interval_seconds,
            language,
            sftp: None,
            forwards: None,
            exec_only: None,
            dashboard: false,
            broadcast: None,
            palette: None,
            last_tabs_snapshot: String::new(),
            toast: None,
        };
        if let Some(target) = local_git_target(None) {
            app.git.refresh(&app.application, target, true);
        }
        if app.profile.is_some() {
            app.restore_tabs();
        }
        app
    }

    fn accent(&self) -> Color32 {
        self.profile
            .as_ref()
            .map(|profile| theme::accent_from_hex(&profile.accent_hex))
            .unwrap_or(theme::DEFAULT_ACCENT)
    }

    /// Opens the profile editor with the saved values and requests focus on the
    /// name field (ARK-411).
    fn reload_profiles(&mut self) {
        self.profiles = self.application.query(ListProfiles).unwrap_or_default();
        if self
            .active_profile
            .is_none_or(|id| !self.profiles.iter().any(|profile| profile.id == id.to_string()))
        {
            self.active_profile = self.profiles.first().and_then(|profile| profile.id.parse().ok());
        }
        self.profile = self.application.query(GetProfile).ok().flatten();
    }

    fn activate_profile(&mut self, id: ProfileId) {
        match self.application.dispatch(SetActiveProfile { id }) {
            Ok(()) => {
                self.active_profile = Some(id);
                self.reload_profiles();
                let _ = theme::UiSettings::from_theme(self.theme)
                    .with_active_profile(Some(id.to_string()))
                    .with_language(self.language)
                    .save(&self.data_dir);
                self.info(t("Perfil activo cambiado."));
            }
            Err(error) => self.error(error.to_string()),
        }
    }

    fn open_new_profile_editor(&mut self) {
        self.profile_create_pending = true;
        self.profile_editor = Some(ProfileDraft::onboarding());
        self.profile_avatar_error = None;
        self.profile_focus_pending = true;
    }

    fn open_profile_editor(&mut self) {
        if let Some(profile) = self.profile.clone() {
            self.profile_editor = Some(ProfileDraft::from_view(&profile));
            self.profile_avatar_error = None;
            self.profile_focus_pending = true;
        }
    }

    /// Writes the current profile to `<data_dir>/profile-export.json`, without
    /// secrets (ARK-412).
    fn export_profile(&mut self) {
        let Some(profile) = self.profile.clone() else {
            self.error(t("No hay un perfil para exportar."));
            return;
        };
        let document = ProfileDocument {
            version: PROFILE_DOCUMENT_VERSION,
            name: profile.name.clone(),
            email: profile.email.clone(),
            accent: Some(profile.accent_hex.clone()),
            avatar_local: profile.avatar_local.clone(),
            use_gravatar: profile.use_gravatar,
        };
        let path = self.data_dir.join("profile-export.json");
        match write_profile_document(&path, &document) {
            Ok(()) => self.info(format!("Perfil exportado en {}.", path.display())),
            Err(error) => self.error(format!("No se pudo exportar el perfil: {error}")),
        }
    }

    /// Reads `<data_dir>/profile-export.json`. When a profile already exists it
    /// asks for confirmation before replacing it (ARK-412).
    fn import_profile(&mut self) {
        let path = self.data_dir.join("profile-export.json");
        let document = match read_profile_document(&path) {
            Ok(document) => document,
            Err(error) => {
                self.error(format!("No se pudo importar el perfil: {error}"));
                return;
            }
        };
        if self.profile.is_some() {
            self.profile_import_pending = Some(document);
        } else {
            self.apply_profile_document(&document);
        }
    }

    /// Validates and persists an imported document, then refreshes the view.
    fn apply_profile_document(&mut self, document: &ProfileDocument) {
        // Validate the public fields through the domain before touching storage.
        match document.into_profile(ProfileId::new(), chrono::Utc::now()) {
            Ok(_) => {}
            Err(error) => {
                self.error(format!("El perfil importado no es válido: {error}"));
                return;
            }
        }
        let save = SaveProfile {
            name: document.name.clone(),
            email: document.email.clone(),
            accent_hex: document.accent.clone(),
        };
        if let Err(error) = self.application.dispatch(save) {
            self.error(format!("No se pudo guardar el perfil importado: {error}"));
            return;
        }
        if let Err(error) = self.application.dispatch(UpdateProfileAvatar {
            local_path: document.avatar_local.clone(),
            cache_path: None,
            use_gravatar: document.use_gravatar,
        }) {
            self.error(format!("No se pudo aplicar el avatar importado: {error}"));
            return;
        }
        self.reload_profile();
        self.info(t("Perfil importado."));
    }

    fn info(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), error: false, born: Instant::now() });
    }

    fn error(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), error: true, born: Instant::now() });
    }

    /// Opens a local repository root in `$VISUAL`, `$EDITOR` or `code`,
    /// reporting any failure in the toast so it is not only a console message.
    fn open_in_editor(&mut self, root: &str) {
        let visual = std::env::var("VISUAL").ok();
        let editor = std::env::var("EDITOR").ok();
        let (program, args) = editor_command(visual.as_deref(), editor.as_deref(), root);
        match Command::new(&program).args(&args).spawn() {
            Ok(_) => self.info(format!("abriendo {root} en {program}…")),
            Err(error) => self.error(format!("no se pudo abrir el editor {program}: {error}")),
        }
    }

    fn reload_hosts(&mut self) {
        match self.application.query(ListHosts) {
            Ok(hosts) => {
                self.hosts = hosts;
                prune_selection(&mut self.selected_hosts, &self.hosts);
            }
            Err(error) => self.error(error.to_string()),
        }
    }

    /// Hosts currently marked in bulk selection mode, in list order.
    fn selected_views(&self) -> Vec<HostView> {
        self.hosts.iter().filter(|host| self.selected_hosts.contains(&host.id)).cloned().collect()
    }

    /// Marks every selected host as favorite through the existing command.
    fn bulk_set_favorite(&mut self) {
        let hosts = self.selected_views();
        if hosts.is_empty() {
            self.info(t("Selecciona al menos un host."));
            return;
        }
        let mut changed = 0usize;
        let mut error = None;
        for host in &hosts {
            match host.id.parse::<HostId>() {
                Ok(id) => match self.application.dispatch(SetFavoriteHost { id, favorite: true }) {
                    Ok(()) => changed += 1,
                    Err(cause) => error = Some(cause.to_string()),
                },
                Err(_) => error = Some("Identificador de host inválido.".to_owned()),
            }
        }
        self.reload_hosts();
        match error {
            Some(error) => {
                self.error(format!("Hosts marcados como favoritos: {changed}. Fallo: {error}"));
            }
            None => self.info(format!("Hosts marcados como favoritos: {changed}.")),
        }
    }

    /// Deletes every selected host after the confirmation modal.
    fn bulk_delete_selected(&mut self) {
        let hosts = self.selected_views();
        let mut deleted = 0usize;
        let mut errors = 0usize;
        for host in &hosts {
            match host.id.parse::<HostId>() {
                Ok(id) => match self.application.dispatch(DeleteHost { id }) {
                    Ok(()) => deleted += 1,
                    Err(_) => errors += 1,
                },
                Err(_) => errors += 1,
            }
        }
        self.reload_hosts();
        self.selected_hosts.clear();
        self.pending_bulk_delete = false;
        if errors == 0 {
            self.selecting = false;
            if !hosts.is_empty() {
                self.info(format!("Hosts eliminados: {deleted}."));
            }
        } else {
            self.error(format!("Hosts eliminados: {deleted}. Con error: {errors}."));
        }
    }

    /// Moves every selected host to `bulk_group` (empty clears the group).
    fn bulk_move_selected(&mut self) {
        let group = self.bulk_group.trim();
        let target = Some(group).filter(|group| !group.is_empty()).map(str::to_owned);
        let hosts = self.selected_views();
        if hosts.is_empty() {
            self.info(t("Selecciona al menos un host."));
            self.bulk_move_open = false;
            return;
        }
        let mut moved = 0usize;
        let mut error = None;
        for host in &hosts {
            match update_for_group(host, target.as_deref()) {
                Ok(command) => match self.application.dispatch(command) {
                    Ok(()) => moved += 1,
                    Err(cause) => error = Some(cause.to_string()),
                },
                Err(message) => error = Some(message),
            }
        }
        self.reload_hosts();
        self.bulk_move_open = false;
        match target {
            Some(group) => match error {
                Some(error) => {
                    self.error(format!("Hosts movidos a «{group}»: {moved}. Fallo: {error}"))
                }
                None => self.info(format!("Hosts movidos a «{group}»: {moved}.")),
            },
            None => match error {
                Some(error) => self.error(format!("Hosts sin grupo: {moved}. Fallo: {error}")),
                None => self.info(format!("Hosts movidos a «Sin grupo»: {moved}.")),
            },
        }
    }

    fn reload_snippets(&mut self) {
        match self.application.query(ListSnippets) {
            Ok(snippets) => self.snippets = snippets,
            Err(error) => self.error(error.to_string()),
        }
    }

    /// Appends a snippet command to the active tab composer. Nothing is sent to
    /// the shell: the user reviews and submits it.
    fn insert_snippet(&mut self, snippet: &SnippetView) {
        let vars = snippet_variables(&snippet.command);
        if vars.is_empty() {
            self.append_snippet_command(snippet);
            return;
        }
        self.snippet_prompt = Some(SnippetPrompt {
            snippet: snippet.clone(),
            values: vec![String::new(); vars.len()],
            vars,
        });
    }

    fn append_snippet_command(&mut self, snippet: &SnippetView) {
        self.append_command(&snippet.command, &snippet.name);
    }

    /// Tab that should receive snippet input: the secondary pane while it has
    /// focus, otherwise the active (primary) tab.
    fn focused_tab(&self) -> Option<usize> {
        match (self.pane.secondary(), self.focus) {
            (Some(secondary), PaneFocus::Secondary) => Some(secondary),
            _ => self.active,
        }
    }

    fn append_command(&mut self, command: &str, label: &str) {
        let Some(index) = self.focused_tab() else {
            self.info(t("Abre un terminal para insertar el snippet."));
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            self.info(t("Abre un terminal para insertar el snippet."));
            return;
        };
        append_snippet(&mut tab.input, command);
        self.info(format!("Snippet «{label}» insertado en el composer."));
    }

    /// Center-crops the local avatar to a 256×256 PNG (ARK-406).
    fn crop_local_avatar(&mut self, draft: &mut ProfileDraft) {
        let source = draft.avatar_local.trim().to_owned();
        if source.is_empty() {
            self.profile_avatar_error =
                Some("Elige un avatar local antes de recortarlo.".to_owned());
            return;
        }
        let bytes = match std::fs::read(&source) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.profile_avatar_error = Some(format!("No se pudo leer {source}: {error}"));
                return;
            }
        };
        let cropped = match cropped_avatar(&bytes) {
            Ok(cropped) => cropped,
            Err(error) => {
                self.profile_avatar_error = Some(error);
                return;
            }
        };
        let Some(profile) = self.profile.clone() else {
            self.profile_avatar_error = Some("Guarda el perfil antes de recortar.".to_owned());
            return;
        };
        let path = self.data_dir.join("avatars").join(format!("{}-crop.png", profile.id));
        match write_private_atomic(&path, &cropped) {
            Ok(()) => {
                draft.avatar_local = path.display().to_string();
                self.profile_avatar_error = None;
                self.info(t("Avatar recortado. Guarda el perfil para aplicarlo."));
            }
            Err(error) => self.profile_avatar_error = Some(error),
        }
    }

    /// Downloads and caches the Gravatar once per profile (ARK-403).
    fn sync_gravatar(&mut self) {
        if let Some(rx) = self.gravatar.rx.take() {
            match rx.try_recv() {
                Ok((id, Ok(bytes))) => {
                    let path = gravatar_cache_path(&self.data_dir, &id);
                    match write_private_atomic(&path, &bytes) {
                        Ok(()) => {
                            self.reload_profile();
                            self.info(t("Avatar de Gravatar guardado en caché."));
                        }
                        Err(error) => self.error(error),
                    }
                }
                Ok((id, Err(error))) => {
                    self.gravatar.attempted.insert(id);
                    self.error(format!("No se pudo descargar Gravatar: {error}"));
                }
                Err(TryRecvError::Empty) => self.gravatar.rx = Some(rx),
                Err(TryRecvError::Disconnected) => {}
            }
        }
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let cache = gravatar_cache_path(&self.data_dir, &profile.id);
        if cache.exists() {
            let url = format!("file://{}", cache.display());
            if let Some(current) = self.profile.as_mut() {
                if current.avatar_url.as_deref() != Some(url.as_str()) {
                    current.avatar_url = Some(url);
                }
            }
            return;
        }
        if self.gravatar.rx.is_some() {
            return;
        }
        if let Some(request) = gravatar_request(&profile, &self.gravatar.attempted, false) {
            self.gravatar.attempted.insert(request.profile_id.clone());
            let (sender, receiver) = mpsc::channel();
            let id = request.profile_id.clone();
            let url = request.url.clone();
            std::thread::spawn(move || {
                let result = fetch_gravatar_bytes(&url);
                let _ = sender.send((id, result));
            });
            self.gravatar.rx = Some(receiver);
        }
    }

    fn reload_profile(&mut self) {
        match self.application.query(GetProfile) {
            Ok(profile) => self.profile = profile,
            Err(error) => self.error(error.to_string()),
        }
    }

    /// Exports the vault to the default JSON file. Local file I/O only, so it is
    /// safe to run synchronously from the UI thread.
    fn export_vault(&mut self) {
        match self.application.dispatch(ExportVault {}) {
            Ok(report) => {
                let profile = if report.has_profile { "con perfil" } else { "sin perfil" };
                self.info(format!(
                    "Vault exportado: {} hosts, {} snippets, {profile}. Archivo: {}",
                    report.hosts, report.snippets, report.path
                ));
            }
            Err(error) => self.error(format!("No se pudo exportar el vault: {error}")),
        }
    }

    /// Imports the vault, replacing an existing profile, and refreshes the
    /// sidebar so new hosts, snippets and profile show up immediately.
    fn import_vault(&mut self) {
        match self.application.dispatch(ImportVault { replace_profile: true }) {
            Ok(report) => {
                self.reload_hosts();
                self.reload_snippets();
                self.reload_profile();
                let profile =
                    if report.profile_imported { "perfil importado" } else { "perfil sin cambios" };
                let summary = format!(
                    "Vault importado: {} hosts ({} omitidos), {} snippets ({} omitidos), {profile}.",
                    report.hosts_imported,
                    report.hosts_skipped,
                    report.snippets_imported,
                    report.snippets_skipped
                );
                if let Some(error) = report.errors.first() {
                    self.error(format!("{summary} — primer error: {error}"));
                } else {
                    self.info(summary);
                }
            }
            Err(error) => self.error(format!("No se pudo importar el vault: {error}")),
        }
    }

    /// Imports `~/.ssh/config`. It is a small local file read, so doing it on
    /// the UI thread keeps the code simple and the feedback immediate.
    fn import_ssh_config(&mut self) {
        match self.application.dispatch(ImportSshConfig { path: None }) {
            Ok(report) => {
                self.reload_hosts();
                let summary =
                    format!("{} hosts importados, {} omitidos", report.imported, report.skipped);
                if let Some(error) = report.errors.first() {
                    self.error(format!("{summary} — primer error: {error}"));
                } else {
                    self.info(summary);
                }
            }
            Err(error) => self.error(format!("No se pudo importar la configuración SSH: {error}")),
        }
    }

    /// Opens a control-mode tmux session as its own tab (ARK-217).
    fn open_tmux(&mut self) {
        #[cfg(not(unix))]
        {
            self.error(t("El modo control de tmux solo está soportado en Linux y macOS."));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = self.data_dir.join("integrations");
            if let Err(error) = std::fs::create_dir_all(&dir) {
                self.error(format!("No se pudo crear {}: {error}", dir.display()));
                return;
            }
            let script = dir.join("tmux-control.sh");
            if let Err(error) = std::fs::write(&script, crate::tmux::wrapper_script()) {
                self.error(format!("No se pudo escribir {}: {error}", script.display()));
                return;
            }
            let _ = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700));
            match self.application.dispatch(OpenLocalTerminal {
                cols: 120,
                rows: 32,
                shell: Some(script.display().to_string()),
            }) {
                Ok(opened) => {
                    let mut tab = SessionTab::new(
                        opened.session_id,
                        None,
                        "tmux".into(),
                        "control mode".into(),
                        opened.events,
                        32,
                        120,
                    );
                    tab.enable_tmux_control();
                    if let Ok(cwd) = std::env::current_dir() {
                        tab.cwd = Some(cwd);
                    }
                    self.tabs.push(tab);
                    self.active = Some(self.tabs.len() - 1);
                }
                Err(error) => self.error(format!("No se pudo abrir tmux: {error}")),
            }
        }
    }

    fn open_local(&mut self) {
        match self.application.dispatch(OpenLocalTerminal { cols: 120, rows: 32, shell: None }) {
            Ok(opened) => {
                let mut tab = SessionTab::new(
                    opened.session_id,
                    None,
                    "Terminal local".into(),
                    "shell local".into(),
                    opened.events,
                    32,
                    120,
                );
                if let Ok(cwd) = std::env::current_dir() {
                    tab.cwd = Some(cwd.clone());
                    if let Some(target) = local_git_target(Some(cwd.as_path())) {
                        self.git.refresh(&self.application, target, true);
                    }
                }
                self.tabs.push(tab);
                self.active = Some(self.tabs.len() - 1);
            }
            Err(error) => self.error(format!("No se pudo abrir el terminal local: {error}")),
        }
    }

    fn edit_draft(&self, host: &HostView) -> HostDraft {
        let mut draft = HostDraft::from_view(host);
        if let Ok(host_id) = host.id.parse::<HostId>() {
            match self.application.query(GetKnownHostKeys { host_id }) {
                Ok(keys) => draft.known_keys = keys,
                Err(error) => draft.known_hosts_error = Some(error.to_string()),
            }
        }
        draft
    }

    /// Opens the metrics-only view for an exec-only host (ARK-313).
    fn open_exec_only(&mut self, host: &HostView) {
        let Ok(host_id) = host.id.parse::<HostId>() else {
            self.error(t("Identificador de host inválido."));
            return;
        };
        let (metrics, error) =
            match self.application.dispatch(CollectMetrics { host_id: Some(host_id) }) {
                Ok(metrics) => (Some(metrics), None),
                Err(error) => (None, Some(format!("No se pudieron leer las métricas: {error}"))),
            };
        self.exec_only =
            Some(ExecOnlyPanel { host_id, host_name: host.name.clone(), metrics, error });
    }

    fn render_exec_only(&mut self, ctx: &egui::Context) {
        let Some(panel) = self.exec_only.take() else {
            return;
        };
        let mut close = false;
        let mut refresh = false;
        let mut open_files = false;
        let mut open_forwards = false;
        egui::Window::new(format!("Solo ejecución · {}", panel.host_name))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(t("Este host no abre shell; se muestran métricas y utilidades."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(8.0);
                if let Some(metrics) = &panel.metrics {
                    ui.label(RichText::new(format!("CPU {:.1} %", metrics.cpu_percent())).strong());
                    let load = metrics
                        .load_average()
                        .map(|load| format!("{:.2}", load[0]))
                        .unwrap_or_else(|| "—".to_owned());
                    ui.label(format!(
                        "RAM {:.1} % · carga {load} · uptime {}",
                        metrics.memory_percent(),
                        metrics.uptime_human()
                    ));
                } else if let Some(error) = &panel.error {
                    ui.label(RichText::new(error).small().color(self.theme.red));
                } else {
                    ui.label(
                        RichText::new(t("sin datos de métricas")).small().color(self.theme.muted),
                    );
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Refrescar")).clicked() {
                        refresh = true;
                    }
                    if ui.button(t("Archivos")).clicked() {
                        open_files = true;
                    }
                    if ui.button(t("Reenvíos")).clicked() {
                        open_forwards = true;
                    }
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
            });
        if refresh {
            if let Some(host) =
                self.hosts.iter().find(|host| host.id == panel.host_id.to_string()).cloned()
            {
                self.open_exec_only(&host);
            }
            return;
        }
        if let Some(host) =
            self.hosts.iter().find(|host| host.id == panel.host_id.to_string()).cloned()
        {
            if open_files {
                self.open_sftp(&host);
            }
            if open_forwards {
                self.open_forwards(&host);
            }
        }
        if !close {
            self.exec_only = Some(panel);
        }
    }

    fn render_dashboard(&mut self, ctx: &egui::Context) {
        if !self.dashboard {
            return;
        }
        let mut close = false;
        let mut open: Option<HostView> = None;
        egui::Window::new(t("Dashboard de hosts"))
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                let rows = dashboard_rows(&self.hosts, &self.host_metrics);
                if rows.is_empty() {
                    ui.label(
                        RichText::new(t("Aún no hay hosts guardados."))
                            .small()
                            .color(self.theme.muted),
                    );
                }
                for (host, summary) in rows {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&host.name).strong());
                            ui.label(
                                RichText::new(host.endpoint())
                                    .small()
                                    .monospace()
                                    .color(self.theme.muted),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button(t("Abrir")).clicked() {
                                open = Some(host.clone());
                            }
                            match summary {
                                Some(summary) => {
                                    ui.label(
                                        RichText::new(summary.ram_label())
                                            .small()
                                            .color(self.theme.muted),
                                    );
                                    ui.label(
                                        RichText::new(summary.cpu_label())
                                            .small()
                                            .color(self.theme.muted),
                                    );
                                }
                                None => {
                                    ui.label(
                                        RichText::new(t("sin datos"))
                                            .small()
                                            .color(self.theme.muted),
                                    );
                                }
                            }
                        });
                    });
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
            });
        if let Some(host) = open {
            self.connect_host(&host);
        }
        if close || self.exec_only.is_some() {
            self.dashboard = false;
        }
    }

    fn connect_host(&mut self, host: &HostView) {
        let Ok(host_id) = host.id.parse::<HostId>() else {
            self.error(t("Identificador de host inválido."));
            return;
        };
        if !host.shell_enabled {
            self.open_exec_only(host);
            return;
        }
        match self.application.dispatch(ConnectHost { host_id, cols: 120, rows: 32 }) {
            Ok(opened) => {
                let mut tab = SessionTab::new(
                    opened.session_id,
                    Some(host_id),
                    host.name.clone(),
                    host.endpoint(),
                    opened.events,
                    32,
                    120,
                );
                // Reading the local `known_hosts` is cheap and must never
                // block or break the connection, so a failure only leaves the
                // chip hidden.
                if let Ok(keys) = self.application.query(GetKnownHostKeys { host_id }) {
                    tab.key_info = key_info_summary(&keys);
                    tab.key_details = key_info_tooltip(&keys);
                }
                self.tabs.push(tab);
                self.active = Some(self.tabs.len() - 1);
            }
            Err(error) => self.error(format!("No se pudo conectar: {error}")),
        }
    }

    /// Selects `index` as the primary tab (ARK-207 keeps panes coherent).
    ///
    /// In a split the active tab is the primary pane, so selecting the tab that
    /// currently fills the secondary pane swaps both panes instead of showing
    /// the same tab twice.
    fn select_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if self.pane.secondary() == Some(index) {
            match self.active {
                Some(active) => self.pane = self.pane.with_secondary(active),
                None => self.pane = self.pane.collapse(),
            }
        }
        self.active = Some(index);
    }

    /// Moves a tab and keeps both the active index and the secondary pane
    /// pointing at the same tab (ARK-207).
    fn reorder_tab(&mut self, from: usize, to: usize) {
        if !move_tab(&mut self.tabs, from, to) {
            return;
        }
        self.active = self.active.map(|active| remap_index(active, from, to));
        self.pane = self.pane.after_move(from, to);
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if let Some(tab) = self.tabs.get(index) {
            let _ =
                self.application.dispatch(arka_application::CloseSession { session_id: tab.id });
        }
        let secondary = self.pane.secondary();
        self.tabs.remove(index);
        let len = self.tabs.len();
        let new_active = if len == 0 {
            None
        } else {
            match self.active {
                Some(active) if active == index => {
                    // The primary closes: promote the secondary to avoid losing
                    // the other pane; the split then collapses to a single pane.
                    secondary
                        .map(|secondary| if secondary > index { secondary - 1 } else { secondary })
                        .filter(|secondary| *secondary < len)
                        .or_else(|| Some(index.min(len - 1)))
                }
                Some(active) if active > index => Some(active - 1),
                Some(active) => Some(active),
                None => Some(index.min(len - 1)),
            }
        };
        self.pane = self.pane.after_removal(index, new_active, len);
        self.active = new_active;
        if self.pane.secondary().is_none() {
            self.focus = PaneFocus::Primary;
        }
    }

    /// Splits the workspace so the first other tab fills the secondary pane.
    fn split_pane(&mut self, kind: SplitKind) {
        if let Some(secondary) = self.pane.secondary() {
            // Already split: only re-orient the existing secondary pane.
            self.pane = match kind {
                SplitKind::Right => PaneLayout::Horizontal { secondary },
                SplitKind::Down => PaneLayout::Vertical { secondary },
            };
            return;
        }
        let Some(active) = self.active else {
            self.info(t("Abre un terminal para dividir el área."));
            return;
        };
        let candidate = (0..self.tabs.len()).find(|index| *index != active);
        match candidate
            .and_then(|candidate| PaneLayout::split(kind, active, candidate, self.tabs.len()))
        {
            Some(layout) => {
                self.pane = layout;
                self.focus = PaneFocus::Primary;
            }
            None => self.info(t("Abre otra pestaña para dividir el área.")),
        }
    }

    /// Whether the pane that owns input is a raw terminal.
    fn focused_tab_is_raw(&self) -> bool {
        self.focused_tab().and_then(|index| self.tabs.get(index)).is_some_and(|tab| tab.raw_mode)
    }

    /// Global shortcuts (ARK-224). They are skipped while a raw terminal owns
    /// focus, because there every chord belongs to the remote shell.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.focused_tab_is_raw() {
            return;
        }
        let triggered = Shortcut::ALL.into_iter().find(|shortcut| {
            let (modifiers, key) = shortcut.chord();
            ctx.input_mut(|input| input.consume_key(modifiers, key))
        });
        let Some(shortcut) = triggered else {
            return;
        };
        match shortcut {
            Shortcut::NewTab => self.open_local(),
            Shortcut::CloseTab => {
                if let Some(active) = self.active {
                    self.close_tab(active);
                }
            }
            Shortcut::NextTab => self.cycle_tab(true),
            Shortcut::PrevTab => self.cycle_tab(false),
            Shortcut::Search => self.open_search(),
            Shortcut::CommandPalette => self.open_palette(),
            Shortcut::SplitRight => self.split_pane(SplitKind::Right),
            Shortcut::SplitDown => self.split_pane(SplitKind::Down),
            Shortcut::ClosePane => {
                self.pane = self.pane.collapse();
                self.focus = PaneFocus::Primary;
            }
        }
    }

    /// Marks visible tabs as active and turns queued notifications and
    /// Markdown exports into toasts and files (ARK-513/514).
    fn drain_tab_events(&mut self, ctx: &egui::Context) {
        let active = self.active;
        let secondary = self.pane.secondary();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            tab.set_active(Some(index) == active || Some(index) == secondary);
        }
        let mut notifications = Vec::new();
        let mut exports = Vec::new();
        for tab in &mut self.tabs {
            if let Some(notification) = tab.take_notification() {
                notifications.push(notification);
            }
            if let Some(export) = tab.take_export() {
                exports.push(export);
            }
        }
        let window_focused = ctx.input(|input| input.focused);
        for notification in notifications {
            self.info(format!("{} · {}", notification.title, notification.body));
            if !window_focused {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
        }
        for export in exports {
            let dir = self.data_dir.join("arka-exports");
            let path = dir.join(&export.suggested_name);
            match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, export.content))
            {
                Ok(()) => self.info(format!("Conversación exportada a {}", path.display())),
                Err(error) => {
                    self.error(format!("No se pudo guardar la conversación: {error}"));
                }
            }
        }
    }

    /// Moves the active tab forward or backward, wrapping around.
    fn cycle_tab(&mut self, forward: bool) {
        let len = self.tabs.len();
        if len == 0 {
            return;
        }
        let current = self.active.unwrap_or(0).min(len - 1);
        let next = if forward { (current + 1) % len } else { (current + len - 1) % len };
        self.select_tab(next);
    }

    /// Opens the search panel on the tab that owns input (ARK-209).
    fn open_search(&mut self) {
        let Some(index) = self.focused_tab() else {
            self.info(t("Abre un terminal para buscar."));
            return;
        };
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.search_open = true;
        }
    }

    fn open_palette(&mut self) {
        self.palette =
            Some(PaletteState { query: String::new(), selected: 0, focus_requested: false });
    }

    /// Opens the broadcast composer with no tab selected (ARK-223).
    fn open_broadcast(&mut self) {
        if self.tabs.is_empty() {
            self.info(t("Abre al menos una pestaña para usar broadcast."));
            return;
        }
        self.broadcast = Some(BroadcastState::default());
    }

    /// Sends one command to every selected, writable tab and reports the
    /// outcome in a toast. Tabs that are not connected are skipped instead of
    /// being written to with a channel that cannot accept input.
    fn send_broadcast(&mut self, broadcast: &BroadcastState) {
        let Some(payload) = broadcast_payload(&broadcast.command) else {
            self.error(t("Escribe un comando para enviar."));
            return;
        };
        let (targets, warnings) = broadcast_targets(&self.tabs, &broadcast.selected);
        if targets.is_empty() {
            let detail = if warnings.is_empty() {
                "Selecciona al menos una pestaña conectada.".to_owned()
            } else {
                warnings.join(" ")
            };
            self.error(format!("No se envió el comando. {detail}"));
            return;
        }
        let ids: Vec<_> =
            targets.iter().filter_map(|index| self.tabs.get(*index).map(|tab| tab.id)).collect();
        let mut sent = 0usize;
        let mut failed = 0usize;
        for session_id in ids {
            match self
                .application
                .dispatch(WriteToSession { session_id, data: payload.clone().into_bytes() })
            {
                Ok(()) => sent += 1,
                Err(_) => failed += 1,
            }
        }
        let plurals = if sent == 1 { "" } else { "s" };
        let mut text = format!("Comando enviado a {sent} pestaña{plurals}");
        if failed > 0 {
            text.push_str(&format!("; {failed} falló"));
        }
        if !warnings.is_empty() {
            text.push_str(&format!(". {}", warnings.join(" ")));
        } else {
            text.push('.');
        }
        if failed > 0 || !warnings.is_empty() {
            self.error(text);
        } else {
            self.info(text);
        }
    }

    /// Appends text to the composer of the tab that owns input. Returns `None`
    /// when no tab is open.
    fn append_to_composer(&mut self, text: &str) -> Option<usize> {
        let index = self.focused_tab()?;
        if let Some(tab) = self.tabs.get_mut(index) {
            append_snippet(&mut tab.input, text);
        }
        Some(index)
    }

    /// Inserts a placeholder path and explains how drag-and-drop works
    /// (ARK-510). Nothing is uploaded: only a local path is written.
    fn attach_placeholder(&mut self) {
        let insertion = attachment_insertion(&[PathBuf::from(ATTACHMENT_PLACEHOLDER)]);
        match self.append_to_composer(&insertion) {
            Some(_) => self.info(
                "Arrastra archivos a la ventana para insertar su ruta en el composer. No se suben.",
            ),
            None => self.info(
                "Abre una pestaña para adjuntar. También puedes arrastrar archivos a la ventana.",
            ),
        }
    }

    /// Turns files dropped anywhere on the window into quoted paths in the
    /// focused composer. Non-UTF8, empty and control-heavy paths are skipped.
    fn insert_attachments(&mut self, paths: &[PathBuf]) {
        let insertion = attachment_insertion(paths);
        if insertion.is_empty() {
            self.error(
                "No se adjuntó ninguna ruta: están vacías, no son UTF-8 o son demasiado largas.",
            );
            return;
        }
        match self.append_to_composer(&insertion) {
            Some(_) => self.info(t("Ruta insertada en el composer. Los archivos no se suben.")),
            None => self.info(t("Abre una pestaña para insertar la ruta adjunta.")),
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let paths: Vec<PathBuf> = ctx.input(|input| {
            input.raw.dropped_files.iter().map(|file| file.path().to_path_buf()).collect()
        });
        if !paths.is_empty() {
            self.insert_attachments(&paths);
        }
    }

    /// Actions offered by the palette: static commands plus one per host.
    fn palette_actions(&self) -> Vec<PaletteAction> {
        let mut actions = vec![PaletteAction::NewLocal];
        for host in &self.hosts {
            actions.push(PaletteAction::ConnectHost {
                id: host.id.clone(),
                label: format!("Conectar: {}", host.name),
            });
            actions.push(PaletteAction::OpenFilesFor {
                id: host.id.clone(),
                label: format!("Archivos: {}", host.name),
            });
            actions.push(PaletteAction::ForwardsFor {
                id: host.id.clone(),
                label: format!("Reenvíos: {}", host.name),
            });
        }
        actions.extend([
            PaletteAction::OpenFiles,
            PaletteAction::Forwards,
            PaletteAction::Search,
            PaletteAction::SplitRight,
            PaletteAction::SplitDown,
            PaletteAction::CloseTab,
            PaletteAction::Profile,
            PaletteAction::Appearance,
            PaletteAction::RefreshGit,
            PaletteAction::OpenChanges,
            PaletteAction::Dashboard,
            PaletteAction::Broadcast,
            PaletteAction::Voice,
            PaletteAction::Tmux,
        ]);
        actions
    }

    fn run_palette_action(&mut self, action: PaletteAction) {
        match action {
            PaletteAction::NewLocal => self.open_local(),
            PaletteAction::ConnectHost { id, label } => {
                match self.hosts.iter().find(|host| host.id == id).cloned() {
                    Some(host) => self.connect_host(&host),
                    None => self.error(format!("No se encontró el host de «{label}».")),
                }
            }
            PaletteAction::Search => self.open_search(),
            PaletteAction::OpenFiles => {
                let host = self
                    .active
                    .and_then(|index| self.tabs.get(index))
                    .and_then(|tab| tab.host_id)
                    .and_then(|id| {
                        self.hosts
                            .iter()
                            .find(|host| host.id.parse::<HostId>().ok() == Some(id))
                            .cloned()
                    });
                match host {
                    Some(host) => self.open_sftp(&host),
                    None => self.info(t("Abre una pestaña SSH guardada para ver sus archivos.")),
                }
            }
            PaletteAction::OpenFilesFor { id, label } => {
                match self.hosts.iter().find(|host| host.id == id).cloned() {
                    Some(host) => self.open_sftp(&host),
                    None => self.error(format!("No se encontró el host de «{label}».")),
                }
            }
            PaletteAction::Forwards => {
                let host = self
                    .active
                    .and_then(|index| self.tabs.get(index))
                    .and_then(|tab| tab.host_id)
                    .and_then(|id| {
                        self.hosts
                            .iter()
                            .find(|host| host.id.parse::<HostId>().ok() == Some(id))
                            .cloned()
                    });
                match host {
                    Some(host) => self.open_forwards(&host),
                    None => self.info(t("Abre una pestaña SSH guardada para ver sus reenvíos.")),
                }
            }
            PaletteAction::ForwardsFor { id, label } => {
                match self.hosts.iter().find(|host| host.id == id).cloned() {
                    Some(host) => self.open_forwards(&host),
                    None => self.error(format!("No se encontró el host de «{label}».")),
                }
            }
            PaletteAction::SplitRight => self.split_pane(SplitKind::Right),
            PaletteAction::SplitDown => self.split_pane(SplitKind::Down),
            PaletteAction::CloseTab => match self.active {
                Some(active) => self.close_tab(active),
                None => self.info(t("No hay pestaña que cerrar.")),
            },
            PaletteAction::Profile => match self.profile.clone() {
                Some(_) => self.open_profile_editor(),
                None => self.info(t("Crea tu perfil para editarlo.")),
            },
            PaletteAction::Appearance => {
                if self.profile.is_some() {
                    self.open_profile_editor();
                    self.info(t("La apariencia está en «Tu perfil»."));
                } else {
                    self.info(t("Completa el onboarding para cambiar la apariencia."));
                }
            }
            PaletteAction::RefreshGit => {
                if let Some(target) = self.active_git_target() {
                    self.git.refresh(&self.application, target, true);
                } else {
                    self.info(t("No hay un destino git para refrescar."));
                }
            }
            PaletteAction::Dashboard => self.dashboard = true,
            PaletteAction::Voice => self.start_voice(),
            PaletteAction::Tmux => self.open_tmux(),
            PaletteAction::OpenChanges => {
                let root = self
                    .git
                    .context
                    .as_ref()
                    .and_then(|context| context.git())
                    .map(|git| git.root().to_owned());
                match root {
                    Some(root) => self.open_changes(&root),
                    None => self.info(t("No hay repositorio git para abrir cambios.")),
                }
            }
            PaletteAction::Broadcast => self.open_broadcast(),
        }
    }

    /// Reopens the tabs saved by a previous run, skipping missing hosts.
    fn restore_tabs(&mut self) {
        let snapshots = load_tabs(&self.data_dir);
        let (targets, warnings) = plan_restore(&snapshots, &self.hosts);
        if !warnings.is_empty() {
            self.error(warnings.join(" "));
        }
        for target in targets {
            match target {
                RestoreTarget::Local => self.open_local(),
                RestoreTarget::Remote(host_id) => {
                    if let Some(host) = self
                        .hosts
                        .iter()
                        .find(|host| host.id.parse::<HostId>().ok() == Some(host_id))
                        .cloned()
                    {
                        self.connect_host(&host);
                    }
                }
            }
        }
        self.last_tabs_snapshot = render_tab_snapshot(&snapshot_tabs(&self.tabs));
    }

    /// Persists the tab list whenever it changes. Errors are intentionally
    /// silent: a read-only data dir must not spam a toast every frame.
    fn persist_tabs(&mut self) {
        let snapshots = snapshot_tabs(&self.tabs);
        let rendered = render_tab_snapshot(&snapshots);
        if rendered == self.last_tabs_snapshot {
            return;
        }
        if save_tabs(&self.data_dir, &snapshots).is_ok() {
            self.last_tabs_snapshot = rendered;
        }
    }

    /// Broadcast modal (ARK-223): pick tabs, type one command, send it.
    fn render_broadcast(&mut self, ctx: &egui::Context) {
        let Some(mut broadcast) = self.broadcast.take() else {
            return;
        };
        let mut close = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        let mut send = false;
        egui::Window::new(t("Broadcast a pestañas"))
            .collapsible(false)
            .resizable(false)
            .default_width(540.0)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 90.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(t("Envía el mismo comando a las pestañas seleccionadas."))
                        .small()
                        .color(self.theme.muted),
                );
                if self.tabs.is_empty() {
                    ui.label(t("No hay pestañas abiertas."));
                } else {
                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                        for (index, tab) in self.tabs.iter().enumerate() {
                            let mut checked = broadcast.selected.contains(&index);
                            let label = format!("{} · {}", tab.title, tab.status.label());
                            if ui.checkbox(&mut checked, label).changed() {
                                if checked {
                                    broadcast.selected.insert(index);
                                } else {
                                    broadcast.selected.remove(&index);
                                }
                            }
                        }
                    });
                }
                ui.separator();
                ui.add(
                    egui::TextEdit::singleline(&mut broadcast.command)
                        .hint_text("Comando a enviar…")
                        .desired_width(f32::INFINITY),
                );
                let (targets, warnings) = broadcast_targets(&self.tabs, &broadcast.selected);
                for warning in &warnings {
                    ui.label(RichText::new(warning).small().color(self.theme.amber));
                }
                let ready = broadcast_payload(&broadcast.command).is_some();
                let total = broadcast.selected.len();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !targets.is_empty() && ready,
                            egui::Button::new(format!("Enviar a {total}")),
                        )
                        .clicked()
                    {
                        send = true;
                    }
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
            });
        if send {
            close = true;
            self.send_broadcast(&broadcast);
        }
        if close {
            self.broadcast = None;
        } else {
            self.broadcast = Some(broadcast);
        }
    }

    /// Command palette modal (ARK-511).
    fn render_palette(&mut self, ctx: &egui::Context) {
        let Some(mut palette) = self.palette.take() else {
            return;
        };
        let actions = self.palette_actions();

        // Consume navigation keys before the text field is built so the field
        // does not move its cursor with the arrows.
        let escape = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        let down = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown));
        let up = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowUp));
        let enter = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));

        let mut close = escape;
        let mut run = None;
        egui::Window::new(t("Paleta de comandos"))
            .collapsible(false)
            .resizable(false)
            .default_width(520.0)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 90.0))
            .show(ctx, |ui| {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut palette.query)
                        .hint_text("Filtra acciones y hosts…")
                        .desired_width(f32::INFINITY),
                );
                if !palette.focus_requested {
                    response.request_focus();
                    palette.focus_requested = true;
                }
                if response.changed() {
                    palette.selected = 0;
                }
                ui.label(
                    RichText::new(t("↑↓ mover · Enter ejecutar · Esc cerrar"))
                        .small()
                        .color(self.theme.muted),
                );
                ui.separator();

                let filtered = filter_actions(&palette.query, &actions);
                if filtered.is_empty() {
                    palette.selected = 0;
                } else {
                    if down {
                        palette.selected = (palette.selected + 1) % filtered.len();
                    }
                    if up {
                        palette.selected = (palette.selected + filtered.len() - 1) % filtered.len();
                    }
                    if palette.selected >= filtered.len() {
                        palette.selected = filtered.len() - 1;
                    }
                }

                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    if filtered.is_empty() {
                        ui.label(
                            RichText::new(t("Sin coincidencias.")).small().color(self.theme.muted),
                        );
                    }
                    for (index, action) in filtered.iter().enumerate() {
                        if ui.selectable_label(index == palette.selected, action.label()).clicked()
                        {
                            run = Some(action.clone());
                        }
                    }
                });

                if enter && !filtered.is_empty() {
                    run = filtered.get(palette.selected).cloned();
                }
            });

        if let Some(action) = run {
            close = true;
            self.run_palette_action(action);
        }
        if close {
            self.palette = None;
        } else {
            self.palette = Some(palette);
        }
    }

    /// Target the git panel should follow: the active tab's working copy, or
    /// the local current directory when no tab is open.
    fn active_git_target(&self) -> Option<GitTarget> {
        match self.active.and_then(|index| self.tabs.get(index)) {
            Some(tab) => tab_git_target(tab),
            None => local_git_target(None),
        }
    }

    fn finish_onboarding(&mut self) {
        let Some(draft) = self.onboarding.clone() else {
            return;
        };
        match self.application.dispatch(draft.command()) {
            Ok(id) => {
                self.active_profile = Some(id);
                self.reload_profiles();
                let _ = theme::UiSettings::from_theme(self.theme)
                    .with_active_profile(Some(id.to_string()))
                    .with_language(self.language)
                    .save(&self.data_dir);
                self.onboarding = None;
                self.reload_hosts();
                self.open_local();
                self.info(t("Perfil creado. ¡Bienvenido a Arka!"));
            }
            Err(error) => {
                if let Some(draft) = self.onboarding.as_mut() {
                    draft.error = Some(error.to_string());
                }
            }
        }
    }

    fn render_shell(&mut self, ui: &mut Ui) {
        egui::Panel::top("topbar").exact_size(58.0).show(ui, |ui| self.render_topbar(ui));
        egui::Panel::bottom("statusbar").exact_size(32.0).show(ui, |ui| self.render_statusbar(ui));
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(300.0)
            .size_range(egui::Rangef::new(240.0, 430.0))
            .show(ui, |ui| self.render_sidebar(ui));
        egui::Panel::right("metrics-panel")
            .resizable(true)
            .default_size(310.0)
            .size_range(egui::Rangef::new(260.0, 470.0))
            .show(ui, |ui| self.render_metrics(ui));
        egui::CentralPanel::default().show(ui, |ui| self.render_workspace(ui));
    }

    fn render_topbar(&mut self, ui: &mut Ui) {
        let accent = self.accent();
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new(t("ARKA")).size(22.0).strong().color(accent));
            ui.label(RichText::new(t("terminal")).small().color(self.theme.muted));
            ui.add_space(12.0);
            if ui.button(t("Abrir terminal local")).clicked() {
                self.open_local();
            }
            if ui.button(t("+ Host")).clicked() {
                self.draft = Some(HostDraft::new());
            }
            if ui.button(t("Conexión rápida")).clicked() {
                self.quick = Some(QuickConnectDraft::new());
            }
            if ui
                .button("Comandos")
                .on_hover_text(format!(
                    "{} ({})",
                    Shortcut::CommandPalette.label(),
                    Shortcut::CommandPalette.keys_label()
                ))
                .clicked()
            {
                self.open_palette();
            }
            if ui
                .button("Broadcast")
                .on_hover_text(t("Enviar un comando a varias pestañas"))
                .clicked()
            {
                self.open_broadcast();
            }
            if ui
                .button("Adjuntar")
                .on_hover_text(
                    "Arrastra archivos a la ventana; se inserta su ruta en el composer. No se suben.",
                )
                .clicked()
            {
                self.attach_placeholder();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let profile = self.profile.clone();
                if let Some(profile) = profile {
                    let profiles = self.profiles.clone();
                    let active = self.active_profile;
                    let can_delete = profiles.len() > 1;
                    let mut switch = None;
                    let mut create = false;
                    let mut edit = false;
                    let mut delete = false;
                    ui.menu_button(
                        format!("{} ▾", profile.name),
                        |ui| {
                            for candidate in &profiles {
                                let selected =
                                    active.is_some_and(|id| id.to_string() == candidate.id);
                                if ui.selectable_label(selected, &candidate.name).clicked() {
                                    switch = candidate.id.parse::<ProfileId>().ok();
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button(t("Nuevo perfil")).clicked() {
                                create = true;
                                ui.close();
                            }
                            if ui.button(t("Editar perfil")).clicked() {
                                edit = true;
                                ui.close();
                            }
                            if ui.button(t("Buscar actualizaciones…")).clicked() {
                                self.open_update_check();
                                ui.close();
                            }
                            if ui.button(t("Sincronizar perfil…")).clicked() {
                                self.profile_sync = Some(ProfileSyncPanel {
                                    path: self
                                        .data_dir
                                        .join("profile-sync.enc")
                                        .display()
                                        .to_string(),
                                    passphrase: String::new(),
                                    error: None,
                                });
                                ui.close();
                            }
                            if ui
                                .add_enabled(can_delete, egui::Button::new(t("Eliminar perfil")))
                                .clicked()
                            {
                                delete = true;
                                ui.close();
                            }
                        },
                    );
                    if let Some(id) = switch {
                        self.activate_profile(id);
                    }
                    if create {
                        self.open_new_profile_editor();
                    }
                    if edit {
                        self.open_profile_editor();
                    }
                    if delete {
                        self.pending_profile_delete = self.profile.clone();
                    }
                    theme::avatar(
                        ui,
                        profile.avatar_url.as_deref(),
                        &profile.initials,
                        accent,
                        30.0,
                    );
                }
                ui.label(RichText::new(t("SSH · PTY · métricas")).small().color(self.theme.muted));
            });
        });
    }

    fn render_sidebar(&mut self, ui: &mut Ui) {
        let accent = self.accent();
        ui.add_space(8.0);

        if let Some(profile) = self.profile.clone() {
            Frame::new().fill(self.theme.card).corner_radius(12).inner_margin(12).show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::avatar(
                        ui,
                        profile.avatar_url.as_deref(),
                        &profile.initials,
                        accent,
                        40.0,
                    );
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&profile.name).strong());
                        ui.label(
                            RichText::new(
                                profile.email.clone().unwrap_or_else(|| "sin email".into()),
                            )
                            .small()
                            .color(self.theme.muted),
                        );
                    });
                });
            });
            ui.add_space(8.0);
        }

        if ui
            .add_sized([ui.available_width(), 36.0], egui::Button::new(t("Abrir terminal local")))
            .clicked()
        {
            self.open_local();
        }
        ui.horizontal(|ui| {
            if ui
                .small_button("Exportar vault")
                .on_hover_text(
                    "Guarda hosts, snippets y perfil en vault-export.json, sin contraseñas",
                )
                .clicked()
            {
                self.export_vault();
            }
            if ui
                .small_button("Importar vault")
                .on_hover_text(t(
                    "Importa vault-export.json y omite hosts y snippets que ya existan",
                ))
                .clicked()
            {
                self.import_vault();
            }
        });
        ui.add_space(12.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new(t("HOSTS")).small().color(self.theme.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button(t("+ Añadir")).clicked() {
                    self.draft = Some(HostDraft::new());
                }
                if ui
                    .small_button("Importar SSH config")
                    .on_hover_text(t("Añade los hosts de ~/.ssh/config que aún no estén guardados"))
                    .clicked()
                {
                    self.import_ssh_config();
                }
                let toggle = if self.selecting { "Cancelar" } else { "Seleccionar" };
                if ui
                    .small_button(toggle)
                    .on_hover_text(t("Marca varios hosts para actuar en bloque"))
                    .clicked()
                {
                    self.selecting = !self.selecting;
                    if !self.selecting {
                        self.selected_hosts.clear();
                    }
                }
            });
        });

        ui.add(
            egui::TextEdit::singleline(&mut self.host_search)
                .hint_text("Buscar host, IP o tag…")
                .desired_width(f32::INFINITY),
        );
        let choices = group_filter_choices(&self.hosts);
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("host-group-filter")
                .selected_text(self.host_group_filter.label())
                .width((ui.available_width() - 52.0).max(120.0))
                .show_ui(ui, |ui| {
                    for choice in &choices {
                        ui.selectable_value(
                            &mut self.host_group_filter,
                            choice.clone(),
                            choice.label(),
                        );
                    }
                });
            if self.host_group_filter != GroupFilter::All && ui.small_button(t("×")).clicked() {
                self.host_group_filter = GroupFilter::All;
            }
        });

        let mut bulk_action: Option<BulkAction> = None;
        if self.selecting {
            let count = self.selected_hosts.len();
            Frame::new().fill(self.theme.panel).corner_radius(8).inner_margin(6).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("{} seleccionados", hosts_label(count)))
                            .small()
                            .color(self.theme.muted),
                    );
                    if ui
                        .add_enabled(count > 0, egui::Button::new(t("Favorito")).small())
                        .on_hover_text(t("Marcar los hosts seleccionados como favoritos"))
                        .clicked()
                    {
                        bulk_action = Some(BulkAction::Favorite);
                    }
                    if ui
                        .add_enabled(count > 0, egui::Button::new(t("Mover a grupo…")).small())
                        .on_hover_text(t("Cambiar el grupo de los hosts seleccionados"))
                        .clicked()
                    {
                        bulk_action = Some(BulkAction::Move);
                    }
                    if ui
                        .add_enabled(count > 0, egui::Button::new(t("Eliminar")).small())
                        .on_hover_text(t("Eliminar los hosts seleccionados"))
                        .clicked()
                    {
                        bulk_action = Some(BulkAction::Delete);
                    }
                });
            });
        }
        ui.add_space(4.0);

        let mut reasons: HashMap<String, String> = HashMap::new();
        let filtered: Vec<HostView> = rank_hosts(&self.host_search, &self.hosts)
            .into_iter()
            .filter(|entry| self.host_group_filter.matches(entry.host.group.as_deref()))
            .map(|entry| {
                if let Some(reason) = entry.reason {
                    let _ = reasons.insert(entry.host.id.clone(), reason);
                }
                entry.host
            })
            .collect();
        let tree = group_tree(&filtered);
        let grouped = !tree.is_empty() && !should_flatten(&tree);

        let mut action: Option<HostAction> = None;
        let mut snippet_action: Option<SnippetAction> = None;
        egui::ScrollArea::vertical().id_salt("host-list").auto_shrink([false, false]).show(
            ui,
            |ui| {
                if filtered.is_empty() {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if self.hosts.is_empty() {
                                "Aún no tienes hosts guardados."
                            } else if self.host_search.trim().is_empty() {
                                "Ningún host en este grupo."
                            } else {
                                "Ningún host coincide con la búsqueda."
                            })
                            .small()
                            .color(self.theme.muted),
                        );
                        if self.hosts.is_empty() && ui.button(t("Añadir tu primer host")).clicked()
                        {
                            action = Some(HostAction::Add);
                        }
                    });
                }
                if grouped {
                    group_nodes(
                        ui,
                        &tree,
                        accent,
                        &self.theme,
                        self.selecting,
                        &self.selected_hosts,
                        &reasons,
                        &self.host_git,
                        &self.host_metrics,
                        &mut action,
                    );
                } else if let Some(node) = tree.first() {
                    for host in &node.hosts {
                        if let Some(selected) = host_card(
                            ui,
                            host,
                            accent,
                            &self.theme,
                            self.selecting,
                            self.selected_hosts.contains(&host.id),
                            reasons.get(&host.id).map(String::as_str),
                            self.host_git.get(&host.id),
                            self.host_metrics.get(&host.id),
                        ) {
                            action = Some(selected);
                        }
                    }
                }
                ui.add_space(12.0);
                ui.separator();
                ui.label(RichText::new(t("LOCAL")).small().color(self.theme.muted));
                Frame::new().fill(self.theme.card).corner_radius(10).inner_margin(10).show(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            theme::avatar(ui, None, ">_", self.theme.muted, 30.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new(t("Esta máquina")).strong());
                                ui.label(
                                    RichText::new(t("shell local con PTY"))
                                        .small()
                                        .color(self.theme.muted),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button(t("Abrir")).clicked() {
                                    action = Some(HostAction::Local);
                                }
                            });
                        });
                    },
                );

                ui.add_space(12.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("SNIPPETS")).small().color(self.theme.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button("+ Añadir")
                            .on_hover_text(t("Guardar un comando reutilizable"))
                            .clicked()
                        {
                            snippet_action = Some(SnippetAction::Add);
                        }
                    });
                });
                if self.snippets.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(t("Aún no tienes snippets. Guarda comandos frecuentes."))
                            .small()
                            .color(self.theme.muted),
                    );
                } else {
                    ui.add_space(4.0);
                    for snippet in &self.snippets {
                        if let Some(selected) = snippet_card(ui, snippet, &self.theme) {
                            snippet_action = Some(selected);
                        }
                    }
                }
            },
        );

        match action {
            Some(HostAction::Connect(host)) => self.connect_host(&host),
            Some(HostAction::OpenFiles(host)) => self.open_sftp(&host),
            Some(HostAction::Forwards(host)) => self.open_forwards(&host),
            Some(HostAction::Edit(host)) => self.draft = Some(self.edit_draft(&host)),
            Some(HostAction::Duplicate(host)) => match host.id.parse::<HostId>() {
                Ok(id) => {
                    let name = format!("{} (copia)", host.name);
                    match self.application.dispatch(DuplicateHost { id, name }) {
                        Ok(_) => {
                            self.reload_hosts();
                            self.info(t("Host duplicado."));
                        }
                        Err(error) => self.error(error.to_string()),
                    }
                }
                Err(_) => self.error(t("Identificador de host inválido.")),
            },
            Some(HostAction::Delete(host)) => self.pending_delete = Some(host),
            Some(HostAction::SetFavorite(host)) => {
                let favorite = !host.favorite;
                match host.id.parse::<HostId>() {
                    Ok(id) => match self.application.dispatch(SetFavoriteHost { id, favorite }) {
                        Ok(()) => {
                            self.reload_hosts();
                            self.info(if favorite {
                                "Host marcado como favorito."
                            } else {
                                "Host quitado de favoritos."
                            });
                        }
                        Err(error) => self.error(error.to_string()),
                    },
                    Err(_) => self.error(t("Identificador de host inválido.")),
                }
            }
            Some(HostAction::Add) => self.draft = Some(HostDraft::new()),
            Some(HostAction::Local) => self.open_local(),
            Some(HostAction::ToggleSelect(id)) => {
                let _ = toggle_selection(&mut self.selected_hosts, &id);
            }
            None => {}
        }

        match bulk_action {
            Some(BulkAction::Favorite) => self.bulk_set_favorite(),
            Some(BulkAction::Move) => {
                self.bulk_group.clear();
                self.bulk_move_open = true;
            }
            Some(BulkAction::Delete) => self.pending_bulk_delete = true,
            None => {}
        }

        match snippet_action {
            Some(SnippetAction::Insert(snippet)) => self.insert_snippet(&snippet),
            Some(SnippetAction::Edit(snippet)) => {
                self.snippet_draft = Some(SnippetDraft::from_view(&snippet));
            }
            Some(SnippetAction::Delete(snippet)) => self.pending_snippet_delete = Some(snippet),
            Some(SnippetAction::Add) => self.snippet_draft = Some(SnippetDraft::new()),
            None => {}
        }
    }

    /// Tab strip with selection, close, split controls and reordering (ARK-207).
    fn render_tab_strip(&mut self, ui: &mut Ui) {
        if self.tabs.is_empty() {
            return;
        }
        let mut select = None;
        let mut close = None;
        let mut reorder = None;
        let mut split = None;
        let mut collapse = false;

        ui.horizontal_wrapped(|ui| {
            for (index, tab) in self.tabs.iter().enumerate() {
                let marker = match tab.status {
                    TabStatus::Connected => "●",
                    TabStatus::Connecting | TabStatus::Reconnecting => "◐",
                    TabStatus::Failed => "×",
                    TabStatus::Closed => "○",
                };
                let selected = self.active == Some(index);
                let fill = if selected { self.theme.panel } else { Color32::TRANSPARENT };
                let frame = Frame::new()
                    .fill(fill)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let drag = ui.dnd_drag_source(
                                egui::Id::unique(("arka-tab-drag", index)),
                                index,
                                |ui| {
                                    ui.label(
                                        RichText::new(format!("{marker} {}", tab.title)).size(13.0),
                                    );
                                },
                            );
                            if drag.response.clicked() {
                                select = Some(index);
                            }
                            if tab.bell {
                                ui.label(
                                    RichText::new(t("!")).small().strong().color(self.theme.amber),
                                )
                                .on_hover_text(t("Este terminal pide atención"));
                            }
                            if ui.small_button(t("×")).on_hover_text(t("Cerrar pestaña")).clicked()
                            {
                                close = Some(index);
                            }
                        });
                    });
                let response = frame.response;
                if let Some(dragged) = response.dnd_release_payload::<usize>() {
                    if *dragged != index {
                        reorder = Some((*dragged, index));
                    }
                }
                response.context_menu(|ui| {
                    if ui
                        .add_enabled(index > 0, egui::Button::new(t("Mover a la izquierda")))
                        .clicked()
                    {
                        reorder = Some((index, index - 1));
                    }
                    if ui
                        .add_enabled(
                            index + 1 < self.tabs.len(),
                            egui::Button::new(t("Mover a la derecha")),
                        )
                        .clicked()
                    {
                        reorder = Some((index, index + 1));
                    }
                });
                ui.add_space(2.0);
            }
            ui.separator();
            if self.pane.secondary().is_some() {
                if ui
                    .small_button("Cerrar panel")
                    .on_hover_text(t("Cerrar el panel secundario (Ctrl+Shift+W)"))
                    .clicked()
                {
                    collapse = true;
                }
            } else {
                if ui
                    .small_button("Dividir →")
                    .on_hover_text(format!(
                        "{} ({})",
                        Shortcut::SplitRight.label(),
                        Shortcut::SplitRight.keys_label()
                    ))
                    .clicked()
                {
                    split = Some(SplitKind::Right);
                }
                if ui
                    .small_button("Dividir ↓")
                    .on_hover_text(format!(
                        "{} ({})",
                        Shortcut::SplitDown.label(),
                        Shortcut::SplitDown.keys_label()
                    ))
                    .clicked()
                {
                    split = Some(SplitKind::Down);
                }
            }
        });

        if let Some((from, to)) = reorder {
            self.reorder_tab(from, to);
        }
        if let Some(index) = select {
            self.select_tab(index);
        }
        if let Some(index) = close {
            self.close_tab(index);
        }
        if collapse {
            self.pane = self.pane.collapse();
            self.focus = PaneFocus::Primary;
        }
        if let Some(kind) = split {
            self.split_pane(kind);
        }
        if let Some(index) = self.active.and_then(|index| self.tabs.get_mut(index)) {
            index.bell = false;
        }
    }

    fn render_workspace(&mut self, ui: &mut Ui) {
        self.render_tab_strip(ui);

        let Some(index) = self.active else {
            self.render_empty(ui);
            return;
        };
        if index >= self.tabs.len() {
            self.active = None;
            self.pane = self.pane.collapse();
            self.focus = PaneFocus::Primary;
            self.render_empty(ui);
            return;
        }

        // Defensive normalisation: a split never shows the primary tab twice
        // nor a stale index. Anything invalid collapses to a single pane.
        let layout = match self.pane {
            PaneLayout::Horizontal { secondary }
                if secondary < self.tabs.len() && secondary != index =>
            {
                PaneLayout::Horizontal { secondary }
            }
            PaneLayout::Vertical { secondary }
                if secondary < self.tabs.len() && secondary != index =>
            {
                PaneLayout::Vertical { secondary }
            }
            _ => PaneLayout::Single,
        };
        self.pane = layout;
        let Some(secondary) = layout.secondary() else {
            self.focus = PaneFocus::Primary;
            self.render_pane(ui, index, true);
            return;
        };

        let application = Arc::clone(&self.application);
        let profile = self.profile.clone();
        let accent = self.accent();
        match layout {
            PaneLayout::Horizontal { .. } => {
                egui::Panel::right("pane-secondary-right")
                    .resizable(true)
                    .default_size((ui.available_width() * 0.5).max(240.0))
                    .size_range(egui::Rangef::new(180.0, (ui.available_width() - 180.0).max(180.0)))
                    .show(ui, |ui| {
                        self.render_secondary_pane(
                            ui,
                            secondary,
                            &application,
                            profile.as_ref(),
                            accent,
                        );
                    });
            }
            PaneLayout::Vertical { .. } => {
                egui::Panel::bottom("pane-secondary-bottom")
                    .resizable(true)
                    .default_size((ui.available_height() * 0.5).max(180.0))
                    .size_range(egui::Rangef::new(
                        120.0,
                        (ui.available_height() - 160.0).max(120.0),
                    ))
                    .show(ui, |ui| {
                        self.render_secondary_pane(
                            ui,
                            secondary,
                            &application,
                            profile.as_ref(),
                            accent,
                        );
                    });
            }
            PaneLayout::Single => {}
        }
        // Metrics and git follow `active`, so only the primary pane feeds them.
        self.render_pane(ui, index, true);
    }

    /// Renders one tab and records which pane owns input when it is clicked.
    fn render_pane(&mut self, ui: &mut Ui, index: usize, primary: bool) {
        let application = Arc::clone(&self.application);
        let profile = self.profile.clone();
        let accent = self.accent();
        let pane_rect = ui.available_rect_before_wrap();
        {
            let Some(tab) = self.tabs.get_mut(index) else {
                return;
            };
            tab.render(ui, &application, profile.as_ref(), accent);
        }
        if ui.rect_contains_pointer(pane_rect) && ui.input(|input| input.pointer.any_pressed()) {
            self.focus = if primary { PaneFocus::Primary } else { PaneFocus::Secondary };
        }
    }

    /// Secondary pane: a header picker plus the chosen tab's own view.
    fn render_secondary_pane(
        &mut self,
        ui: &mut Ui,
        secondary: usize,
        application: &Arc<Application>,
        profile: Option<&ProfileView>,
        accent: Color32,
    ) {
        let mut chosen_apply = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("PANEL SECUNDARIO")).small().color(self.theme.muted));
            let title = self.tabs.get(secondary).map(|tab| tab.title.clone()).unwrap_or_default();
            let mut chosen = Some(secondary);
            egui::ComboBox::from_id_salt("pane-secondary-picker").selected_text(title).show_ui(
                ui,
                |ui| {
                    for (index, tab) in self.tabs.iter().enumerate() {
                        if Some(index) == self.active {
                            continue;
                        }
                        ui.selectable_value(&mut chosen, Some(index), &tab.title);
                    }
                },
            );
            if let Some(chosen) = chosen.filter(|chosen| *chosen != secondary) {
                chosen_apply = Some(chosen);
            }
        });
        if let Some(chosen) = chosen_apply {
            if chosen < self.tabs.len() && Some(chosen) != self.active {
                self.pane = self.pane.with_secondary(chosen);
            }
        }
        ui.separator();
        let Some(secondary) = self.pane.secondary() else {
            return;
        };
        let pane_rect = ui.available_rect_before_wrap();
        {
            let Some(tab) = self.tabs.get_mut(secondary) else {
                return;
            };
            tab.render(ui, application, profile, accent);
        }
        if ui.rect_contains_pointer(pane_rect) && ui.input(|input| input.pointer.any_pressed()) {
            self.focus = PaneFocus::Secondary;
        }
    }

    fn render_empty(&mut self, ui: &mut Ui) {
        let accent = self.accent();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.17).max(24.0));
            ui.label(RichText::new(t("ARKA")).size(36.0).strong().color(accent));
            ui.label(
                RichText::new(t("Terminal con conversación, SSH y salud del servidor."))
                    .color(self.theme.muted),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(t(
                    "Local o remoto. Chat para el día a día, terminal real para TUIs.",
                ))
                .small()
                .color(self.theme.muted),
            );
            ui.add_space(22.0);
            if ui.add_sized([260.0, 40.0], egui::Button::new(t("Abrir terminal local"))).clicked() {
                self.open_local();
            }
            if ui.add_sized([260.0, 40.0], egui::Button::new(t("Añadir un host SSH"))).clicked() {
                self.draft = Some(HostDraft::new());
            }
            if !self.hosts.is_empty() {
                ui.add_space(14.0);
                ui.label(
                    RichText::new(t("También puedes conectar desde la lista de hosts."))
                        .small()
                        .color(self.theme.muted),
                );
            }
        });
    }

    fn render_metrics(&mut self, ui: &mut Ui) {
        let accent = self.accent();
        // ARK-306: the configured interval is pushed into every tab before
        // polling, so the header matches the real cadence.
        let _ = ui
            .label(
                RichText::new(metrics_interval_label(self.metrics_interval_seconds))
                    .small()
                    .color(self.theme.muted),
            )
            .on_hover_text(t("Intervalo de sondeo configurado en config.json (1–300 s)."));
        let Some(index) = self.active else {
            ui.add_space(12.0);
            ui.label(RichText::new(t("MÉTRICAS")).small().color(self.theme.muted));
            ui.label(
                RichText::new(t("Abre o selecciona una sesión para ver CPU, RAM y latencia."))
                    .small()
                    .color(self.theme.muted),
            );
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        tab.render_metrics(ui, accent);
    }

    fn render_statusbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new(t("datos")).small().color(self.theme.muted));
            ui.label(
                RichText::new(self.data_dir.display().to_string()).small().color(self.theme.muted),
            );
            ui.separator();
            self.render_git_chip(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(tab) = self.active.and_then(|index| self.tabs.get(index)) {
                    ui.label(RichText::new(tab.status.label()).small().color(tab.status.color()));
                    if let Some(metrics) = &tab.metrics.latest {
                        ui.label(
                            RichText::new(format!("CPU {:.0}%", metrics.cpu_percent()))
                                .small()
                                .color(self.theme.muted),
                        );
                        ui.label(
                            RichText::new(format!("RAM {:.0}%", metrics.memory_percent()))
                                .small()
                                .color(self.theme.muted),
                        );
                        ui.label(
                            RichText::new(format_latency(metrics.latency_ms()))
                                .small()
                                .color(latency_color(metrics.latency_ms())),
                        );
                    }
                }
            });
        });
    }

    fn render_git_chip(&mut self, ui: &mut Ui) {
        let target = self.active_git_target();
        let remote = target.as_ref().is_some_and(GitTarget::is_remote);
        theme::chip(ui, if remote { "git remoto" } else { "git" }, self.theme.muted);

        if self.git.pending {
            ui.add(egui::Spinner::new().size(12.0));
            if self.git.context.is_none() {
                ui.label(RichText::new(t("leyendo git…")).small().color(self.theme.muted));
            }
        }

        let mut open_root: Option<String> = None;
        let mut open_changes: Option<String> = None;
        if let Some(context) = &self.git.context {
            match context.git() {
                Some(git) => {
                    ui.label(
                        RichText::new(format!("{} · {}", context.name(), git.summary()))
                            .small()
                            .color(if git.is_dirty() {
                                self.theme.amber
                            } else {
                                self.theme.green
                            }),
                    );
                    if let Some(head) = git.head() {
                        ui.label(RichText::new(head).small().color(self.theme.muted));
                    }
                    if !remote {
                        if ui
                            .small_button("Cambios")
                            .on_hover_text(t("Ver diff, stage/unstage y commit"))
                            .clicked()
                        {
                            open_changes = Some(git.root().to_owned());
                        }
                        if ui
                            .small_button("Abrir editor")
                            .on_hover_text(t("Abre el repo con $VISUAL, $EDITOR o code"))
                            .clicked()
                        {
                            open_root = Some(git.root().to_owned());
                        }
                    }
                }
                None => {
                    ui.label(
                        RichText::new(t("sin repositorio git")).small().color(self.theme.muted),
                    );
                }
            }
        } else if let Some(error) = &self.git.error {
            ui.label(RichText::new(error).small().color(self.theme.red));
        } else if !self.git.pending {
            ui.label(RichText::new(t("detectando git…")).small().color(self.theme.muted));
        }

        if let Some(root) = open_root {
            self.open_in_editor(&root);
        }
        if let Some(root) = open_changes {
            self.open_changes(&root);
        }

        if ui.small_button(t("↻")).on_hover_text(t("Volver a detectar rama y estado")).clicked() {
            if let Some(target) = target {
                self.git.refresh(&self.application, target, true);
            }
        }
    }

    fn render_onboarding(&mut self, ui: &mut Ui) {
        let mut save = false;
        let accent;
        {
            let Some(draft) = self.onboarding.as_mut() else {
                return;
            };
            accent = theme::accent_from_hex(&draft.accent);
            ui.vertical_centered(|ui| {
                ui.add_space(34.0);
                ui.label(RichText::new(t("ARKA")).size(34.0).strong().color(accent));
                ui.label(
                    RichText::new(t("Tu terminal SSH, con conversación y métricas."))
                        .color(self.theme.muted),
                );
                ui.add_space(18.0);

                ui.allocate_ui_with_layout(
                    Vec2::new(540.0, 460.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        Frame::new()
                            .fill(self.theme.panel)
                            .corner_radius(16)
                            .inner_margin(22)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    for step in 0..ProfileDraft::STEP_COUNT {
                                        let active = draft.step == step;
                                        ui.label(
                                            RichText::new(format!("{}", step + 1))
                                                .strong()
                                                .color(if active { accent } else { self.theme.muted }),
                                        );
                                        if step + 1 < ProfileDraft::STEP_COUNT {
                                            ui.label(
                                                RichText::new(t("—"))
                                                    .color(if active {
                                                        accent
                                                    } else {
                                                        self.theme.muted
                                                    }),
                                            );
                                        }
                                    }
                                });
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(draft.step_title())
                                        .size(20.0)
                                        .strong(),
                                );
                                ui.add_space(8.0);

                                match draft.step {
                                    0 => {
                                        ui.label(
                                            RichText::new(
                                                "Arka usará este nombre en el saludo y en tus mensajes.",
                                            )
                                            .small()
                                            .color(self.theme.muted),
                                        );
                                        ui.add_space(6.0);
                                        field(ui, &self.theme, "Nombre", &mut draft.name, "Tu nombre");
                                    }
                                    1 => {
                                        ui.label(
                                            RichText::new(
                                                "Si pones tu email, Arka descarga tu avatar de Gravatar. Es opcional.",
                                            )
                                            .small()
                                            .color(self.theme.muted),
                                        );
                                        ui.add_space(6.0);
                                        field(
                                            ui,
                                            &self.theme,
                                            "Email",
                                            &mut draft.email,
                                            "tu@email.com",
                                        );
                                        ui.add_space(10.0);
                                        ui.vertical_centered(|ui| {
                                            theme::avatar(
                                                ui,
                                                draft.gravatar_url().as_deref(),
                                                &theme::initials(&draft.name),
                                                accent,
                                                92.0,
                                            );
                                        });
                                    }
                                    2 => {
                                        ui.label(
                                            RichText::new(t("Se usa en acentos, burbujas y botones."))
                                                .small()
                                                .color(self.theme.muted),
                                        );
                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            for hex in [
                                                "#2dd4bf", "#60a5fa", "#f97316", "#f472b6",
                                                "#a3e635",
                                            ] {
                                                let color = theme::accent_from_hex(hex);
                                                let (rect, response) = ui.allocate_exact_size(
                                                    Vec2::splat(34.0),
                                                    Sense::click(),
                                                );
                                                ui.painter().circle_filled(
                                                    rect.center(),
                                                    15.0,
                                                    color,
                                                );
                                                if draft.accent == hex {
                                                    ui.painter().circle_stroke(
                                                        rect.center(),
                                                        17.0,
                                                        Stroke::new(2.0, self.theme.text),
                                                    );
                                                }
                                                if response.clicked() {
                                                    draft.accent = hex.into();
                                                }
                                            }
                                        });
                                        ui.add_space(8.0);
                                        field(ui, &self.theme, "Color personalizado", &mut draft.accent, "#2dd4bf");
                                    }
                                    _ => {
                                        ui.label(
                                            RichText::new(
                                                "Revisa tu perfil y empieza. Podrás editarlo después.",
                                            )
                                            .small()
                                            .color(self.theme.muted),
                                        );
                                        ui.add_space(10.0);
                                        ui.horizontal(|ui| {
                                            theme::avatar(
                                                ui,
                                                draft.gravatar_url().as_deref(),
                                                &theme::initials(&draft.name),
                                                accent,
                                                64.0,
                                            );
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(&draft.name).size(18.0).strong(),
                                                );
                                                ui.label(
                                                    RichText::new(
                                                        if draft.email.trim().is_empty() {
                                                            "sin email (avatar con iniciales)"
                                                                .to_owned()
                                                        } else {
                                                            draft.email.clone()
                                                        },
                                                    )
                                                    .small()
                                                    .color(self.theme.muted),
                                                );
                                                theme::chip(ui, &draft.accent, accent);
                                            });
                                        });
                                        ui.add_space(10.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Los datos se guardan en {}",
                                                self.data_dir.display()
                                            ))
                                            .small()
                                            .color(self.theme.muted),
                                        );
                                    }
                                }

                                if let Some(error) = &draft.error {
                                    ui.add_space(6.0);
                                    ui.label(RichText::new(error).small().color(self.theme.red));
                                }

                                ui.add_space(14.0);
                                ui.horizontal(|ui| {
                                    if draft.step > 0 && ui.button(t("Atrás")).clicked() {
                                        draft.back();
                                    }
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if draft.step + 1 < ProfileDraft::STEP_COUNT {
                                                if ui.button(t("Continuar")).clicked() {
                                                    draft.next();
                                                }
                                            } else if ui.button(t("Empezar")).clicked() {
                                                save = true;
                                            }
                                        },
                                    );
                                });
                            });
                    },
                );
            });
        }

        if save {
            self.finish_onboarding();
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        self.render_host_editor(ctx);
        self.render_profile_editor(ctx);
        self.render_delete_confirm(ctx);
        self.render_bulk_delete_confirm(ctx);
        self.render_bulk_group(ctx);
        self.render_host_key_prompt(ctx);
        self.render_auth_prompt(ctx);
        self.render_snippet_editor(ctx);
        self.render_snippet_delete_confirm(ctx);
        self.render_quick_connect(ctx);
        self.render_snippet_prompt(ctx);
        self.render_changes(ctx);
        self.render_sftp(ctx);
        self.render_forwards(ctx);
        self.render_profile_import_confirm(ctx);
        self.render_profile_delete_confirm(ctx);
        self.render_profile_sync(ctx);
        self.render_update(ctx);
        self.render_broadcast(ctx);
        self.render_palette(ctx);
        self.render_exec_only(ctx);
        self.render_dashboard(ctx);
    }

    /// Runs the configured speech-to-text command in a worker thread and
    /// inserts its stdout into the focused composer (ARK-515).
    fn start_voice(&mut self) {
        if self.voice.is_some() {
            self.info(t("Ya hay un dictado en curso."));
            return;
        }
        let Some(command) = self.voice_command.clone() else {
            self.error(
                "Configura voice_command en config.json con un comando que imprima la \
                 transcripción en stdout.",
            );
            return;
        };
        let Some((program, args)) = voice_words(&command) else {
            self.error(t("voice_command está vacío o mal formado."));
            return;
        };
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = Command::new(&program)
                .args(&args)
                .output()
                .map_err(|error| format!("no se pudo ejecutar {program}: {error}"))
                .and_then(|output| {
                    if output.status.success() {
                        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                        if text.is_empty() {
                            Err("el dictado no devolvió texto.".to_owned())
                        } else {
                            Ok(text)
                        }
                    } else {
                        Err(format!("{program} terminó con {}", output.status))
                    }
                });
            let _ = sender.send(result);
        });
        self.voice = Some(VoiceState {
            rx: Some(receiver),
            deadline: Instant::now() + Duration::from_secs(60),
        });
        self.info(t("Escuchando…"));
    }

    fn poll_voice(&mut self) {
        let Some(voice) = self.voice.as_mut() else {
            return;
        };
        if voice.deadline < Instant::now() {
            self.voice = None;
            self.error(t("El dictado superó el tiempo límite de 60 s."));
            return;
        }
        let Some(rx) = voice.rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(text)) => {
                self.voice = None;
                if let Some(index) = self.focused_tab() {
                    if let Some(tab) = self.tabs.get_mut(index) {
                        if !tab.input.is_empty() && !tab.input.ends_with(' ') {
                            tab.input.push(' ');
                        }
                        tab.input.push_str(&text);
                    }
                }
                self.info(t("Dictado insertado en el composer."));
            }
            Ok(Err(error)) => {
                self.voice = None;
                self.error(error);
            }
            Err(TryRecvError::Empty) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.rx = Some(rx);
                }
            }
            Err(TryRecvError::Disconnected) => self.voice = None,
        }
    }

    fn open_update_check(&mut self) {
        let (url, key) = match (&self.update_url, &self.update_key) {
            (Some(url), Some(key)) => (url.clone(), key.clone()),
            _ => {
                self.error(
                    "Configura update_manifest_url y update_public_key en config.json para buscar \
                     actualizaciones.",
                );
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = check_for_update(&url, &key, env!("CARGO_PKG_VERSION"), &current_target())
                .map_err(|error| error.to_string());
            let _ = sender.send(UpdateMessage::Check(result));
        });
        self.update = Some(UpdatePanel {
            status: Some("Buscando actualizaciones…".to_owned()),
            rx: Some(receiver),
            ..UpdatePanel::default()
        });
    }

    fn poll_update(&mut self) {
        let Some(panel) = self.update.as_mut() else {
            return;
        };
        let Some(rx) = panel.rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(UpdateMessage::Check(Ok(UpdateCheck::Available { manifest, artifact }))) => {
                panel.status = Some(format!("Versión {} disponible.", manifest.version));
                panel.manifest = Some(manifest);
                panel.artifact = Some(artifact);
            }
            Ok(UpdateMessage::Check(Ok(UpdateCheck::UpToDate { version }))) => {
                panel.status = Some(format!("Ya estás en la última versión ({version})."));
            }
            Ok(UpdateMessage::Check(Ok(UpdateCheck::NoArtifactForTarget { version }))) => {
                panel.status =
                    Some(format!("La versión {version} no tiene binario para esta plataforma."));
            }
            Ok(UpdateMessage::Check(Err(error))) => panel.error = Some(error),
            Ok(UpdateMessage::Downloaded(Ok(path))) => {
                panel.downloaded = Some(path.display().to_string());
            }
            Ok(UpdateMessage::Downloaded(Err(error))) => panel.error = Some(error),
            Err(TryRecvError::Empty) => panel.rx = Some(rx),
            Err(TryRecvError::Disconnected) => {}
        }
    }

    fn download_update(&mut self) {
        let Some(panel) = self.update.as_mut() else {
            return;
        };
        let Some(artifact) = panel.artifact.clone() else {
            return;
        };
        let dir = self.data_dir.join("updates");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = download_artifact(&artifact, &dir).map_err(|error| error.to_string());
            let _ = sender.send(UpdateMessage::Downloaded(result));
        });
        panel.rx = Some(receiver);
        panel.status = Some("Descargando actualización…".to_owned());
    }

    fn render_update(&mut self, ctx: &egui::Context) {
        let Some(panel) = self.update.as_mut() else {
            return;
        };
        let mut close = false;
        let mut download = false;
        egui::Window::new(t("Actualizaciones"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                if let Some(status) = &panel.status {
                    ui.label(RichText::new(status).strong());
                }
                if let Some(manifest) = &panel.manifest {
                    if !manifest.notes.is_empty() {
                        ui.label(RichText::new(&manifest.notes).small().color(self.theme.muted));
                    }
                }
                if let Some(path) = &panel.downloaded {
                    ui.label(
                        RichText::new(format!("Descargado en {path}. Instálalo manualmente."))
                            .small()
                            .color(self.theme.green),
                    );
                }
                if let Some(error) = &panel.error {
                    announce_error(ui, &self.theme, error);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if panel.artifact.is_some()
                        && panel.downloaded.is_none()
                        && ui.button(t("Descargar")).clicked()
                    {
                        download = true;
                    }
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
            });
        if download {
            self.download_update();
        }
        if close {
            self.update = None;
        }
    }

    fn export_profile_sync(&mut self, panel: &mut ProfileSyncPanel) {
        let Some(profile) = self.profile.clone() else {
            panel.error = Some("No hay un perfil para sincronizar.".to_owned());
            return;
        };
        if panel.passphrase.trim().is_empty() {
            panel.error = Some("La passphrase no puede estar vacía.".to_owned());
            return;
        }
        let document = ProfileDocument {
            version: PROFILE_DOCUMENT_VERSION,
            name: profile.name.clone(),
            email: profile.email.clone(),
            accent: Some(profile.accent_hex.clone()),
            avatar_local: profile.avatar_local.clone(),
            use_gravatar: profile.use_gravatar,
        };
        let json = match serde_json::to_vec(&document) {
            Ok(json) => json,
            Err(error) => {
                panel.error = Some(format!("No se pudo serializar el perfil: {error}"));
                return;
            }
        };
        let envelope = match encrypt_profile_sync(&json, &panel.passphrase) {
            Ok(envelope) => envelope,
            Err(error) => {
                panel.error = Some(error.to_string());
                return;
            }
        };
        match write_private_atomic(Path::new(panel.path.trim()), envelope.as_bytes()) {
            Ok(()) => {
                panel.error = None;
                self.info(format!("Perfil cifrado guardado en {}.", panel.path.trim()));
            }
            Err(error) => panel.error = Some(error),
        }
    }

    fn import_profile_sync(&mut self, panel: &mut ProfileSyncPanel) {
        if panel.passphrase.trim().is_empty() {
            panel.error = Some("La passphrase no puede estar vacía.".to_owned());
            return;
        }
        let envelope = match std::fs::read_to_string(panel.path.trim()) {
            Ok(text) => text,
            Err(error) => {
                panel.error = Some(format!("No se pudo leer {}: {error}", panel.path.trim()));
                return;
            }
        };
        let plain = match decrypt_profile_sync(&envelope, &panel.passphrase) {
            Ok(plain) => plain,
            Err(error) => {
                panel.error = Some(error.to_string());
                return;
            }
        };
        match serde_json::from_slice::<ProfileDocument>(&plain) {
            Ok(document) => {
                panel.error = None;
                self.profile_sync = None;
                if self.profile.is_some() {
                    self.profile_import_pending = Some(document);
                } else {
                    self.apply_profile_document(&document);
                }
            }
            Err(error) => {
                panel.error = Some(format!("El perfil sincronizado no es válido: {error}"))
            }
        }
    }

    fn render_profile_sync(&mut self, ctx: &egui::Context) {
        let Some(mut panel) = self.profile_sync.take() else {
            return;
        };
        let mut close = false;
        let mut export = false;
        let mut import = false;
        egui::Window::new(t("Sincronizar perfil"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    RichText::new(
                        "Arka no sube nada: guarda un archivo cifrado en la carpeta que ya sincronizas.",
                    )
                    .small()
                    .color(self.theme.muted),
                );
                ui.add_space(6.0);
                field(ui, &self.theme, "Archivo", &mut panel.path, "/ruta/al/perfil.enc");
                ui.label(RichText::new(t("Passphrase")).small().color(self.theme.muted));
                ui.add(
                    egui::TextEdit::singleline(&mut panel.passphrase)
                        .password(true)
                        .hint_text("frase secreta")
                        .desired_width(f32::INFINITY),
                );
                if let Some(error) = &panel.error {
                    announce_error(ui, &self.theme, error);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Exportar")).clicked() {
                        export = true;
                    }
                    if ui.button(t("Importar")).clicked() {
                        import = true;
                    }
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
            });
        if export {
            self.export_profile_sync(&mut panel);
        }
        if import {
            self.import_profile_sync(&mut panel);
        }
        if close {
            self.profile_sync = None;
        } else if !import {
            self.profile_sync = Some(panel);
        }
    }

    fn render_profile_delete_confirm(&mut self, ctx: &egui::Context) {
        let Some(profile) = self.pending_profile_delete.clone() else {
            return;
        };
        let mut close = false;
        let mut confirm = false;
        egui::Window::new(t("Eliminar perfil"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("¿Eliminar el perfil «{}»?", profile.name));
                ui.label(
                    RichText::new(t("Los hosts, snippets y contraseñas no se borran."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        close = true;
                    }
                    if ui.button(t("Eliminar")).clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            if let Ok(id) = profile.id.parse::<ProfileId>() {
                match self.application.dispatch(DeleteProfile { id }) {
                    Ok(()) => {
                        self.reload_profiles();
                        if let Some(active) = self.active_profile {
                            let _ = theme::UiSettings::from_theme(self.theme)
                                .with_active_profile(Some(active.to_string()))
                                .with_language(self.language)
                                .save(&self.data_dir);
                        }
                        self.info(t("Perfil eliminado."));
                    }
                    Err(error) => self.error(error.to_string()),
                }
            }
        }
        if close || confirm {
            self.pending_profile_delete = None;
        }
    }

    /// Confirms replacing the current profile with an imported document
    /// (ARK-412). Hosts, snippets and secrets are never touched.
    fn render_profile_import_confirm(&mut self, ctx: &egui::Context) {
        let Some(document) = self.profile_import_pending.clone() else {
            return;
        };
        let mut close = false;
        let mut confirm = false;
        egui::Window::new(t("Importar perfil"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("¿Reemplazar el perfil actual por «{}»?", document.name));
                ui.label(
                    RichText::new(t("Tus hosts, snippets y contraseñas se conservan."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        close = true;
                    }
                    if ui.button(t("Reemplazar")).clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.apply_profile_document(&document);
        }
        if close || confirm {
            self.profile_import_pending = None;
        }
    }

    /// Opens the SFTP manager for a saved host. Quick-connect tabs are not
    /// offered because they have no persisted host to resolve credentials.
    fn open_sftp(&mut self, host: &HostView) {
        let Ok(host_id) = host.id.parse::<HostId>() else {
            self.error(t("Identificador de host inválido."));
            return;
        };
        self.sftp =
            Some(SftpPanel::open(&self.application, host_id, host.name.clone(), &self.data_dir));
    }

    /// Draws the SFTP modal and forwards its toast to the shell (ARK-111).
    fn render_sftp(&mut self, ctx: &egui::Context) {
        let Some(mut panel) = self.sftp.take() else {
            return;
        };
        let outcome = panel.render(ctx, &self.application, &self.theme);
        if let Some((text, error)) = outcome.toast {
            if error {
                self.error(text);
            } else {
                self.info(text);
            }
        }
        if outcome.close {
            self.sftp = None;
        } else {
            self.sftp = Some(panel);
        }
    }

    /// Opens the TCP forwarding manager for a saved host (ARK-110).
    fn open_forwards(&mut self, host: &HostView) {
        let Ok(host_id) = host.id.parse::<HostId>() else {
            self.error(t("Identificador de host inválido."));
            return;
        };
        let mut panel = ForwardsPanel {
            host_id,
            host_name: host.name.clone(),
            rules: Vec::new(),
            remote: false,
            bind_port: String::new(),
            target_host: String::new(),
            target_port: String::new(),
            error: None,
        };
        self.reload_forwards(&mut panel);
        self.forwards = Some(panel);
    }

    /// Refreshes the active rules shown in the forwarding modal.
    fn reload_forwards(&mut self, panel: &mut ForwardsPanel) {
        match self.application.dispatch(ForwardList) {
            Ok(rules) => {
                panel.rules =
                    rules.into_iter().filter(|rule| rule.host_id == panel.host_id).collect();
            }
            Err(error) => panel.error = Some(forward_error_text(&error.to_string())),
        }
    }

    /// Validates the form and starts one local rule on the shared transport.
    fn start_forward(&mut self, panel: &mut ForwardsPanel) {
        let rule = match parse_forward_form(
            panel.remote,
            &panel.bind_port,
            &panel.target_host,
            &panel.target_port,
        ) {
            Ok(rule) => rule,
            Err(message) => {
                panel.error = Some(message);
                return;
            }
        };
        match self.application.dispatch(ForwardStart { host_id: panel.host_id, rule }) {
            Ok(_) => {
                panel.error = None;
                panel.bind_port.clear();
                panel.target_host.clear();
                panel.target_port.clear();
                self.reload_forwards(panel);
                self.info(t("Reenvío iniciado."));
            }
            Err(error) => panel.error = Some(forward_error_text(&error.to_string())),
        }
    }

    /// Stops one rule; the rules list is refreshed afterwards.
    fn stop_forward(&mut self, panel: &mut ForwardsPanel, handle: ForwardHandle) {
        match self.application.dispatch(ForwardStop { handle }) {
            Ok(()) => {
                panel.error = None;
                self.reload_forwards(panel);
                self.info(t("Reenvío detenido."));
            }
            Err(error) => panel.error = Some(forward_error_text(&error.to_string())),
        }
    }

    /// Draws the forwarding modal: active rules above, local-rule form below.
    fn render_forwards(&mut self, ctx: &egui::Context) {
        let Some(mut panel) = self.forwards.take() else {
            return;
        };
        let mut close = false;
        let mut start = false;
        let mut stop: Option<ForwardHandle> = None;

        egui::Window::new(t("Reenvíos de puertos"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.label(RichText::new(&panel.host_name).strong().size(16.0));
                ui.label(
                    RichText::new(t("Los reenvíos usan la conexión SSH de este host."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(6.0);
                ui.label(RichText::new(t("Reglas activas")).small().color(self.theme.muted));
                if panel.rules.is_empty() {
                    ui.label(
                        RichText::new(t("No hay reenvíos activos."))
                            .small()
                            .color(self.theme.muted),
                    );
                } else {
                    for active in &panel.rules {
                        let (kind, color) = match &active.rule {
                            ForwardRule::Local { .. } => ("local", self.theme.green),
                            ForwardRule::Remote { .. } => ("remoto", self.theme.amber),
                        };
                        ui.horizontal(|ui| {
                            theme::chip(ui, kind, color);
                            ui.label(
                                RichText::new(format!(
                                    "{}:{} → {}:{}",
                                    active.rule.bind(),
                                    active.rule.bind_port(),
                                    active.rule.target_host(),
                                    active.rule.target_port()
                                ))
                                .monospace()
                                .color(self.theme.text),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button(t("Detener")).clicked() {
                                    stop = Some(active.handle);
                                }
                            });
                        });
                    }
                }
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.label(RichText::new(t("Nueva regla")).small().color(self.theme.muted));
                ui.horizontal(|ui| {
                    let mut remote = panel.remote;
                    ui.selectable_value(&mut remote, false, t("Local (-L)"));
                    ui.selectable_value(&mut remote, true, t("Remoto (-R)"));
                    panel.remote = remote;
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(t("Puerto local")).small().color(self.theme.muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut panel.bind_port)
                                .hint_text("8080")
                                .desired_width(100.0),
                        );
                    });
                    ui.vertical(|ui| {
                        ui.label(RichText::new(t("Host destino")).small().color(self.theme.muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut panel.target_host)
                                .hint_text("db.internal")
                                .desired_width(180.0),
                        );
                    });
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(t("Puerto destino")).small().color(self.theme.muted),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut panel.target_port)
                                .hint_text("5432")
                                .desired_width(100.0),
                        );
                    });
                });
                ui.label(
                    RichText::new(if panel.remote {
                        "El servidor escucha en 127.0.0.1 y conecta al destino local."
                    } else {
                        "La escucha local se fija en 127.0.0.1."
                    })
                    .small()
                    .color(self.theme.muted),
                );
                if let Some(error) = &panel.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).small().color(self.theme.red));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Iniciar")).clicked() {
                        start = true;
                    }
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
            });

        if let Some(handle) = stop {
            self.stop_forward(&mut panel, handle);
        }
        if start {
            self.start_forward(&mut panel);
        }
        if close {
            self.forwards = None;
        } else {
            self.forwards = Some(panel);
        }
    }

    fn open_changes(&mut self, root: &str) {
        let mut panel = ChangesPanel {
            root: root.to_owned(),
            tab: ChangesTab::Files,
            files: Vec::new(),
            selected: None,
            diff: String::new(),
            message: String::new(),
            branches: Vec::new(),
            selected_branch: None,
            new_branch: String::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            add_path: String::new(),
            add_branch: String::new(),
            add_create: false,
            remove_candidate: None,
            remove_force: false,
            submodule_init: true,
            submodule_recursive: true,
            error: None,
        };
        self.reload_changes(&mut panel, true);
        self.reload_git_extras(&mut panel);
        self.changes = Some(panel);
    }

    /// Loads the worktree and submodule lists of the open repository
    /// (ARK-606/607). Called on open and after every action so the modal never
    /// shows a stale list.
    fn reload_git_extras(&self, panel: &mut ChangesPanel) {
        match self.application.dispatch(GitWorktrees { root: panel.root.clone() }) {
            Ok(worktrees) => panel.worktrees = worktrees,
            Err(error) => panel.error = Some(error.to_string()),
        }
        match self.application.dispatch(GitSubmodules { root: panel.root.clone() }) {
            Ok(submodules) => panel.submodules = submodules,
            Err(error) => panel.error = Some(error.to_string()),
        }
    }

    fn reload_changes(&self, panel: &mut ChangesPanel, load_diff: bool) {
        match self.application.dispatch(GitBranches { root: panel.root.clone() }) {
            Ok(branches) => {
                panel.branches = branches;
                let selected_is_valid = panel.selected_branch.as_ref().is_some_and(|selected| {
                    panel.branches.iter().any(|branch| &branch.name == selected)
                });
                if !selected_is_valid {
                    panel.selected_branch = panel
                        .branches
                        .iter()
                        .find(|branch| branch.current)
                        .map(|branch| branch.name.clone())
                        .or_else(|| panel.branches.first().map(|branch| branch.name.clone()));
                }
            }
            Err(error) => panel.error = Some(error.to_string()),
        }
        match self.application.dispatch(GitStatus { root: panel.root.clone() }) {
            Ok(files) => {
                panel.files = files;
                if panel
                    .selected
                    .as_ref()
                    .is_none_or(|selected| !panel.files.iter().any(|file| &file.path == selected))
                {
                    panel.selected = panel.files.first().map(|file| file.path.clone());
                }
                panel.error = None;
            }
            Err(error) => panel.error = Some(error.to_string()),
        }
        if load_diff {
            self.load_changes_diff(panel);
        }
    }

    fn load_changes_diff(&self, panel: &mut ChangesPanel) {
        let Some(path) = panel.selected.clone() else {
            panel.diff.clear();
            return;
        };
        let staged =
            panel.files.iter().find(|file| file.path == path).is_some_and(|file| file.staged);
        match self.application.dispatch(GitDiff { root: panel.root.clone(), file: path, staged }) {
            Ok(diff) => panel.diff = diff,
            Err(error) => panel.error = Some(error.to_string()),
        }
    }

    fn render_changes(&mut self, ctx: &egui::Context) {
        let Some(mut panel) = self.changes.take() else {
            return;
        };
        let mut close = false;
        let mut select = None;
        let mut stage = None;
        let mut unstage = None;
        let mut commit = false;
        let mut refresh = false;
        let mut checkout: Option<(String, bool)> = None;
        let mut add_worktree = false;
        let mut remove_worktree: Option<String> = None;
        let mut cancel_remove = false;
        let mut update_submodules = false;

        egui::Window::new(t("Cambios"))
            .collapsible(false)
            .resizable(true)
            .default_width(860.0)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(RichText::new(&panel.root).small().monospace().color(self.theme.muted));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut panel.tab, ChangesTab::Files, t("Cambios"));
                    ui.selectable_value(&mut panel.tab, ChangesTab::Worktrees, t("Worktrees"));
                    ui.selectable_value(&mut panel.tab, ChangesTab::Submodules, t("Submodules"));
                });
                ui.separator();
                match panel.tab {
                    ChangesTab::Files => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(t("Rama")).small().color(self.theme.muted));
                            egui::ComboBox::from_id_salt("changes-branch")
                                .selected_text(
                                    panel.selected_branch.clone().unwrap_or_else(|| "—".to_owned()),
                                )
                                .show_ui(ui, |ui| {
                                    for branch in &panel.branches {
                                        ui.selectable_value(
                                            &mut panel.selected_branch,
                                            Some(branch.name.clone()),
                                            &branch.name,
                                        );
                                    }
                                });
                            if ui.button(t("Cambiar")).clicked() {
                                if let Some(branch) = panel.selected_branch.clone() {
                                    checkout = Some((branch, false));
                                }
                            }
                            ui.separator();
                            ui.add(
                                egui::TextEdit::singleline(&mut panel.new_branch)
                                    .hint_text("nueva-rama")
                                    .desired_width(140.0),
                            );
                            if ui.button(t("Crear y cambiar")).clicked() {
                                let branch = panel.new_branch.trim();
                                if !branch.is_empty() {
                                    checkout = Some((branch.to_owned(), true));
                                }
                            }
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(240.0, 340.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    egui::ScrollArea::vertical()
                                        .id_salt("changes-files")
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            if panel.files.is_empty() {
                                                ui.label(
                                                    RichText::new(t("sin cambios"))
                                                        .small()
                                                        .color(self.theme.muted),
                                                );
                                            }
                                            for file in &panel.files {
                                                let marker =
                                                    if file.staged { "●" } else { "○" };
                                                let selected = panel.selected.as_deref()
                                                    == Some(file.path.as_str());
                                                if ui
                                                    .selectable_label(
                                                        selected,
                                                        format!("{marker} {}", file.path),
                                                    )
                                                    .clicked()
                                                {
                                                    select = Some(file.path.clone());
                                                }
                                                ui.label(
                                                    RichText::new(&file.status)
                                                        .small()
                                                        .color(self.theme.muted),
                                                );
                                            }
                                        });
                                },
                            );
                            ui.separator();
                            ui.vertical(|ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("changes-diff")
                                    .max_height(340.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        let text = if panel.diff.is_empty() {
                                            "sin diff para el archivo seleccionado"
                                        } else {
                                            &panel.diff
                                        };
                                        ui.label(
                                            RichText::new(text)
                                                .monospace()
                                                .small()
                                                .color(self.theme.text),
                                        );
                                    });
                            });
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t("Mensaje de commit")).small().color(self.theme.muted),
                        );
                        ui.add(
                            egui::TextEdit::multiline(&mut panel.message)
                                .hint_text("Describe el cambio")
                                .desired_rows(2)
                                .desired_width(f32::INFINITY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if let Some(path) = &panel.selected {
                                if ui.button(t("Stage")).clicked() {
                                    stage = Some(path.clone());
                                }
                                if ui.button(t("Unstage")).clicked() {
                                    unstage = Some(path.clone());
                                }
                            }
                            if ui.button(t("Commit")).clicked() {
                                commit = true;
                            }
                        });
                    }
                    ChangesTab::Worktrees => {
                        ui.label(
                            RichText::new(t("Worktrees del repositorio"))
                                .small()
                                .color(self.theme.muted),
                        );
                        egui::ScrollArea::vertical()
                            .id_salt("changes-worktrees")
                            .max_height(220.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if panel.worktrees.is_empty() {
                                    ui.label(
                                        RichText::new(t("sin worktrees"))
                                            .small()
                                            .color(self.theme.muted),
                                    );
                                }
                                for worktree in &panel.worktrees {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(worktree_row(worktree))
                                                .small()
                                                .monospace(),
                                        );
                                        if !worktree.is_main
                                            && ui.small_button(t("Eliminar")).clicked()
                                        {
                                            panel.remove_candidate = Some(worktree.path.clone());
                                            panel.remove_force = false;
                                        }
                                    });
                                }
                            });
                        if let Some(candidate) = panel.remove_candidate.clone() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!("¿Eliminar el worktree «{candidate}»?"))
                                    .small()
                                    .color(self.theme.amber),
                            );
                            ui.horizontal(|ui| {
                                ui.checkbox(
                                    &mut panel.remove_force,
                                    "Forzar (descarta cambios sin commitear)",
                                );
                                if ui.button(t("Confirmar")).clicked() {
                                    remove_worktree = Some(candidate.clone());
                                }
                                if ui.button(t("Cancelar")).clicked() {
                                    cancel_remove = true;
                                }
                            });
                        }
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t("Añadir worktree")).small().color(self.theme.muted),
                        );
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut panel.add_path)
                                    .hint_text("/ruta/del/worktree")
                                    .desired_width(260.0),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut panel.add_branch)
                                    .hint_text("rama (opcional)")
                                    .desired_width(150.0),
                            );
                            ui.checkbox(&mut panel.add_create, t("Crear rama"));
                            if ui.button(t("Añadir")).clicked() {
                                add_worktree = true;
                            }
                        });
                    }
                    ChangesTab::Submodules => {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut panel.submodule_init, t("Inicializar"));
                            ui.checkbox(&mut panel.submodule_recursive, t("Recursivo"));
                            if ui
                                .button("Actualizar")
                                .on_hover_text(t("git submodule update"))
                                .clicked()
                            {
                                update_submodules = true;
                            }
                        });
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("changes-submodules")
                            .max_height(280.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if panel.submodules.is_empty() {
                                    ui.label(
                                        RichText::new(t("sin submódulos"))
                                            .small()
                                            .color(self.theme.muted),
                                    );
                                }
                                for submodule in &panel.submodules {
                                    let status = submodule_status_label(submodule);
                                    let color = if submodule.initialized {
                                        self.theme.green
                                    } else {
                                        self.theme.amber
                                    };
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {} · {} · {status}",
                                                submodule.path,
                                                submodule.url,
                                                short_commit(&submodule.commit),
                                            ))
                                            .small()
                                            .monospace(),
                                        );
                                        theme::chip(ui, status, color);
                                    });
                                }
                            });
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Refrescar")).clicked() {
                        refresh = true;
                    }
                    if ui.button(t("Cerrar")).clicked() {
                        close = true;
                    }
                });
                if let Some(error) = &panel.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).small().color(self.theme.red));
                }
            });

        if close {
            self.changes = None;
            return;
        }
        if let Some(path) = select {
            panel.selected = Some(path);
            self.load_changes_diff(&mut panel);
        }
        if let Some(path) = stage {
            match self.application.dispatch(GitStage { root: panel.root.clone(), file: path }) {
                Ok(()) => self.reload_changes(&mut panel, true),
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if let Some(path) = unstage {
            match self.application.dispatch(GitUnstage { root: panel.root.clone(), file: path }) {
                Ok(()) => self.reload_changes(&mut panel, true),
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if let Some((branch, create)) = checkout {
            match self.application.dispatch(GitCheckout {
                root: panel.root.clone(),
                branch: branch.clone(),
                create,
            }) {
                Ok(()) => {
                    panel.new_branch.clear();
                    self.reload_changes(&mut panel, true);
                    self.info(format!("Rama «{branch}» activa."));
                }
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if commit {
            if panel.message.trim().is_empty() {
                panel.error = Some("El mensaje de commit no puede estar vacío.".into());
            } else {
                match self.application.dispatch(GitCommit {
                    root: panel.root.clone(),
                    message: panel.message.clone(),
                }) {
                    Ok(_) => {
                        panel.message.clear();
                        self.reload_changes(&mut panel, true);
                        self.info(t("Commit creado."));
                    }
                    Err(error) => panel.error = Some(error.to_string()),
                }
            }
        }
        if add_worktree {
            match validate_worktree_form(&panel.add_path, &panel.add_branch, panel.add_create) {
                Ok(request) => match self.application.dispatch(GitWorktreeAdd {
                    root: panel.root.clone(),
                    path: request.path.clone(),
                    branch: request.branch.clone(),
                    create_branch: panel.add_create,
                }) {
                    Ok(()) => {
                        panel.add_path.clear();
                        panel.add_branch.clear();
                        panel.add_create = false;
                        self.reload_git_extras(&mut panel);
                        self.info(format!("Worktree «{}» añadido.", request.path));
                    }
                    Err(error) => panel.error = Some(error.to_string()),
                },
                Err(message) => panel.error = Some(message),
            }
        }
        if let Some(path) = remove_worktree {
            match self.application.dispatch(GitWorktreeRemove {
                root: panel.root.clone(),
                path: path.clone(),
                force: panel.remove_force,
            }) {
                Ok(()) => {
                    panel.remove_candidate = None;
                    panel.remove_force = false;
                    self.reload_git_extras(&mut panel);
                    self.info(format!("Worktree «{path}» eliminado."));
                }
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if cancel_remove {
            panel.remove_candidate = None;
            panel.remove_force = false;
        }
        if update_submodules {
            match self.application.dispatch(GitSubmoduleUpdate {
                root: panel.root.clone(),
                init: panel.submodule_init,
                recursive: panel.submodule_recursive,
            }) {
                Ok(()) => {
                    self.reload_git_extras(&mut panel);
                    self.info(t("Submódulos actualizados."));
                }
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if refresh {
            self.reload_changes(&mut panel, true);
            self.reload_git_extras(&mut panel);
        }
        self.changes = Some(panel);
    }

    fn render_quick_connect(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.quick.take() else {
            return;
        };
        let mut save = false;
        let mut cancel = false;

        egui::Window::new(t("Conexión rápida"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(470.0);
                ui.label(
                    RichText::new(t("Conecta sin guardar el host en el vault."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(6.0);
                field(ui, &self.theme, "Nombre (opcional)", &mut draft.name, "Producción");
                field(ui, &self.theme, "Host o IP", &mut draft.hostname, "ssh.example.com");
                field(ui, &self.theme, "Puerto", &mut draft.port, "22");
                field(ui, &self.theme, "Usuario", &mut draft.username, "deploy");
                ui.add_space(4.0);
                ui.label(RichText::new(t("Autenticación")).small().color(self.theme.muted));
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut draft.auth, AuthKind::Agent, t("Agente SSH"));
                    ui.selectable_value(&mut draft.auth, AuthKind::Password, t("Contraseña"));
                    ui.selectable_value(&mut draft.auth, AuthKind::PrivateKey, t("Clave privada"));
                });
                match draft.auth {
                    AuthKind::Agent => {
                        ui.label(
                            RichText::new(t("Usa SSH_AUTH_SOCK.")).small().color(self.theme.muted),
                        );
                    }
                    AuthKind::Password => {
                        field(ui, &self.theme, "Contraseña", &mut draft.password, "••••••••");
                    }
                    AuthKind::PrivateKey => {
                        field(
                            ui,
                            &self.theme,
                            "Ruta de la clave",
                            &mut draft.key_path,
                            "~/.ssh/id_ed25519",
                        );
                    }
                }
                if let Some(error) = &draft.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).small().color(self.theme.red));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        cancel = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(t("Conectar")).clicked() {
                            save = true;
                        }
                    });
                });
            });

        if save {
            match draft.command(120, 32) {
                Ok(command) => match self.application.dispatch(command) {
                    Ok(opened) => {
                        let tab = SessionTab::new(
                            opened.session_id,
                            opened.host_id,
                            draft.title(),
                            draft.endpoint(),
                            opened.events,
                            32,
                            120,
                        );
                        self.tabs.push(tab);
                        self.active = Some(self.tabs.len() - 1);
                        self.info(t("Conexión rápida abierta."));
                    }
                    Err(error) => {
                        draft.error = Some(error.to_string());
                        self.quick = Some(draft);
                    }
                },
                Err(error) => {
                    draft.error = Some(error);
                    self.quick = Some(draft);
                }
            }
        } else if !cancel {
            self.quick = Some(draft);
        }
    }

    fn render_snippet_prompt(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.snippet_prompt.take() else {
            return;
        };
        let mut insert = false;
        let mut cancel = false;

        egui::Window::new(t("Completar snippet"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(RichText::new(format!("Variables de «{}»", prompt.snippet.name)).strong());
                ui.add_space(6.0);
                for index in 0..prompt.vars.len() {
                    let label = prompt.vars[index].clone();
                    field(ui, &self.theme, &label, &mut prompt.values[index], "");
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        cancel = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(t("Insertar")).clicked() {
                            insert = true;
                        }
                    });
                });
            });

        if insert {
            let pairs: Vec<(String, String)> =
                prompt.vars.iter().cloned().zip(prompt.values.iter().cloned()).collect();
            let command = render_snippet(&prompt.snippet.command, &pairs);
            self.append_command(&command, &prompt.snippet.name);
        } else if !cancel {
            self.snippet_prompt = Some(prompt);
        }
    }

    fn render_snippet_editor(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.snippet_draft.take() else {
            return;
        };
        let accent = self.accent();
        let mut action = None;

        egui::Window::new(if draft.is_editing() { "Editar snippet" } else { "Nuevo snippet" })
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(460.0);
                field(ui, &self.theme, "Nombre", &mut draft.name, "Desplegar api");
                ui.label(RichText::new(t("Comando")).small().color(self.theme.muted));
                ui.add(
                    egui::TextEdit::multiline(&mut draft.command)
                        .hint_text("kubectl rollout restart deploy/api")
                        .desired_rows(4)
                        .desired_width(f32::INFINITY),
                );
                field(ui, &self.theme, "Tags (separados por coma)", &mut draft.tags, "ops, k8s");
                let _ = accent;
                if let Some(error) = &draft.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).small().color(self.theme.red));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        action = Some(SnippetEditorAction::Cancel);
                    }
                    if draft.is_editing() && ui.button(t("Eliminar")).clicked() {
                        action = Some(SnippetEditorAction::Delete);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(t("Guardar")).clicked() {
                            action = Some(SnippetEditorAction::Save);
                        }
                    });
                });
            });

        match action {
            None => self.snippet_draft = Some(draft),
            Some(SnippetEditorAction::Cancel) => {}
            Some(SnippetEditorAction::Delete) => {
                self.pending_snippet_delete = self
                    .snippets
                    .iter()
                    .find(|snippet| Some(&snippet.id) == draft.editing.as_ref())
                    .cloned();
            }
            Some(SnippetEditorAction::Save) => {
                let result = if draft.is_editing() {
                    draft.update_command().map_err(|error| error.to_string()).and_then(|command| {
                        self.application.dispatch(command).map_err(|error| error.to_string())
                    })
                } else {
                    draft.create_command().map_err(|error| error.to_string()).and_then(|command| {
                        self.application
                            .dispatch(command)
                            .map(|_| ())
                            .map_err(|error| error.to_string())
                    })
                };
                match result {
                    Ok(()) => {
                        self.reload_snippets();
                        self.info(t("Snippet guardado."));
                    }
                    Err(error) => {
                        draft.error = Some(error);
                        self.snippet_draft = Some(draft);
                    }
                }
            }
        }
    }

    fn render_snippet_delete_confirm(&mut self, ctx: &egui::Context) {
        let Some(snippet) = self.pending_snippet_delete.clone() else {
            return;
        };
        let mut close = false;
        let mut confirm = false;
        egui::Window::new(t("Eliminar snippet"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new(format!("¿Eliminar el snippet «{}»?", snippet.name)));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        close = true;
                    }
                    if ui.button(t("Eliminar")).clicked() {
                        confirm = true;
                    }
                });
            });

        if confirm {
            match snippet.id.parse::<SnippetId>() {
                Ok(id) => match self.application.dispatch(DeleteSnippet { id }) {
                    Ok(()) => {
                        self.reload_snippets();
                        self.info(t("Snippet eliminado."));
                    }
                    Err(error) => self.error(error.to_string()),
                },
                Err(_) => self.error(t("Identificador de snippet inválido.")),
            }
            self.pending_snippet_delete = None;
            self.snippet_draft = None;
        } else if close {
            self.pending_snippet_delete = None;
        }
    }

    fn poll_host_key_prompts(&mut self) {
        loop {
            match self.host_key_prompts.try_recv() {
                Ok(request) => {
                    if self.pending_host_key.is_none() {
                        self.pending_host_key = Some(request);
                    } else {
                        // Only one confirmation at a time; fail closed for the
                        // others instead of leaving their handshakes hanging.
                        let _ = request.respond.send(HostKeyDecision::Reject);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn render_host_key_prompt(&mut self, ctx: &egui::Context) {
        let Some(request) = self.pending_host_key.take() else {
            return;
        };
        let challenge = &request.challenge;
        let (status, warning) = match challenge.status {
            HostKeyStatus::Unknown => (
                "clave nueva",
                "Este host no estaba en known_hosts. Compara la huella con la que \
                 conozcas del servidor antes de confiar.",
            ),
            HostKeyStatus::Changed => (
                "la clave ha cambiado",
                "La clave ofrecida no coincide con la guardada. Podría ser un \
                 servidor reinstalado o un ataque; verifica la huella antes de \
                 reemplazarla.",
            ),
        };
        let mut decision = None;

        egui::Window::new(t("Verificación de host key"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(
                    RichText::new(format!("{}:{}", challenge.host, challenge.port))
                        .strong()
                        .size(16.0),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Estado")).small().color(self.theme.muted));
                    theme::chip(ui, status, self.theme.amber);
                });
                ui.add_space(6.0);
                ui.label(RichText::new(t("Huella SHA-256")).small().color(self.theme.muted));
                ui.label(RichText::new(&challenge.fingerprint).monospace().color(self.theme.text));
                ui.add_space(4.0);
                ui.label(RichText::new(t("Archivo")).small().color(self.theme.muted));
                ui.label(
                    RichText::new(&challenge.known_hosts_path)
                        .small()
                        .monospace()
                        .color(self.theme.muted),
                );
                ui.add_space(8.0);
                ui.label(RichText::new(warning).small().color(self.theme.amber));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Confiar y guardar")).clicked() {
                        decision = Some(HostKeyDecision::Accept);
                    }
                    if ui.button(t("Rechazar")).clicked() {
                        decision = Some(HostKeyDecision::Reject);
                    }
                });
            });

        match decision {
            Some(decision) => {
                let _ = request.respond.send(decision);
            }
            None => self.pending_host_key = Some(request),
        }
    }

    /// Drains keyboard-interactive challenges (ARK-225).
    ///
    /// Only one modal is shown at a time; extra challenges are cancelled so the
    /// transport fails closed instead of waiting on a dialog the user cannot see.
    fn poll_auth_prompts(&mut self) {
        loop {
            match self.auth_prompts.try_recv() {
                Ok(request) => {
                    if self.pending_auth.is_none() {
                        self.pending_auth = Some(AuthPromptState::new(request));
                    } else {
                        self.auth_prompt_handle.cancel(request.id);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn render_auth_prompt(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.pending_auth.take() else {
            return;
        };

        if state.expired(Instant::now()) {
            self.auth_prompt_handle.cancel(state.id());
            self.error(t("El servidor dejó de esperar la respuesta de autenticación."));
            return;
        }

        let mut submit = false;
        let mut cancel = false;

        egui::Window::new(t("Autenticación interactiva"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(RichText::new(&state.request.host_label).strong().size(16.0));
                if !state.request.name.trim().is_empty() {
                    ui.label(RichText::new(&state.request.name).small().color(self.theme.muted));
                }
                if !state.request.instructions.trim().is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&state.request.instructions).small().color(self.theme.text),
                    );
                }
                ui.add_space(6.0);
                for (field, answer) in state.request.prompts.iter().zip(state.answers.iter_mut()) {
                    ui.label(RichText::new(&field.label).small().color(self.theme.muted));
                    let edit =
                        egui::TextEdit::singleline(&mut **answer).desired_width(f32::INFINITY);
                    let edit = if field.echo { edit } else { edit.password(true) };
                    ui.add(edit);
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t("Las respuestas no se guardan ni se registran."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Enviar")).clicked() {
                        submit = true;
                    }
                    if ui.button(t("Cancelar")).clicked() {
                        cancel = true;
                    }
                });
            });

        if ctx.input(|input| input.key_pressed(Key::Escape)) {
            cancel = true;
        }

        if submit {
            let answers = state.take_answers();
            if !self.auth_prompt_handle.respond(state.id(), answers) {
                self.error(t("La solicitud de autenticación ya no estaba activa."));
            }
            return;
        }
        if cancel {
            self.auth_prompt_handle.cancel(state.id());
            self.info(t("Autenticación cancelada."));
            return;
        }
        self.pending_auth = Some(state);
    }

    fn render_host_editor(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.draft.take() else {
            return;
        };
        let accent = self.accent();
        let candidates = jump_candidates(&self.hosts, draft.editing.as_deref());
        let mut action = None;

        egui::Window::new(if draft.is_editing() { "Editar host" } else { "Nuevo host SSH" })
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(470.0);
                ui.label(
                    RichText::new(t("Los secretos se guardan aparte, nunca en la base de datos."))
                        .small()
                        .color(self.theme.muted),
                );
                ui.add_space(6.0);
                field(ui, &self.theme, "Nombre", &mut draft.name, "Producción");
                field(ui, &self.theme, "Host o IP", &mut draft.hostname, "ssh.example.com");
                field(ui, &self.theme, "Puerto", &mut draft.port, "22");
                field(ui, &self.theme, "Usuario", &mut draft.username, "deploy");
                ui.add_space(4.0);
                ui.label(RichText::new(t("Autenticación")).small().color(self.theme.muted));
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut draft.auth, AuthKind::Agent, t("Agente SSH"));
                    ui.selectable_value(&mut draft.auth, AuthKind::Password, t("Contraseña"));
                    ui.selectable_value(&mut draft.auth, AuthKind::PrivateKey, t("Clave privada"));
                });
                match draft.auth {
                    AuthKind::Agent => {
                        ui.label(
                            RichText::new(t("Usa SSH_AUTH_SOCK (soporte de agente en curso)."))
                                .small()
                                .color(self.theme.muted),
                        );
                    }
                    AuthKind::Password => {
                        field(
                            ui,
                            &self.theme,
                            if draft.is_editing() {
                                "Nueva contraseña (vacío = conservar)"
                            } else {
                                "Contraseña"
                            },
                            &mut draft.password,
                            "••••••••",
                        );
                    }
                    AuthKind::PrivateKey => {
                        field(
                            ui,
                            &self.theme,
                            "Ruta de la clave",
                            &mut draft.key_path,
                            "~/.ssh/id_ed25519",
                        );
                    }
                }
                field(ui, &self.theme, "Grupo", &mut draft.group, "AWS, oficina…");
                field(ui, &self.theme, "Tags (separados por coma)", &mut draft.tags, "prod, web");

                ui.add_space(4.0);
                ui.label(RichText::new(t("Bastión (ProxyJump)")).small().color(self.theme.muted));
                let selected_jump = draft
                    .jump_host_id
                    .as_deref()
                    .and_then(|id| self.hosts.iter().find(|host| host.id == id))
                    .map_or_else(|| "Ninguno".to_owned(), |host| host.name.clone());
                egui::ComboBox::from_id_salt("host-jump-host")
                    .selected_text(selected_jump)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(draft.jump_host_id.is_none(), t("Ninguno")).clicked()
                        {
                            draft.jump_host_id = None;
                        }
                        for candidate in &candidates {
                            let selected =
                                draft.jump_host_id.as_deref() == Some(candidate.id.as_str());
                            if ui
                                .selectable_label(
                                    selected,
                                    format!("{} · {}", candidate.name, candidate.endpoint()),
                                )
                                .clicked()
                            {
                                draft.jump_host_id = Some(candidate.id.clone());
                            }
                        }
                    });
                ui.label(
                    RichText::new(jump_chain_preview(
                        &self.hosts,
                        draft.editing.as_deref(),
                        draft.jump_host_id.as_deref(),
                    ))
                    .small()
                    .color(self.theme.muted),
                );
                if let Some(error) = jump_cycle_error(
                    &self.hosts,
                    draft.editing.as_deref(),
                    draft.jump_host_id.as_deref(),
                ) {
                    ui.label(RichText::new(error).small().color(self.theme.red));
                }
                ui.add_space(6.0);
                ui.checkbox(&mut draft.shell_enabled, t("Solo ejecución (sin shell)"))
                    .on_hover_text(
                        "Conecta para métricas, git, SFTP y reenvíos sin abrir una terminal.",
                    );
                ui.add_space(6.0);
                ui.label(RichText::new(t("Alertas de métricas")).small().color(self.theme.muted));
                ui.columns(2, |cols| {
                    field(&mut cols[0], &self.theme, "CPU %", &mut draft.alert_cpu, "90");
                    field(&mut cols[1], &self.theme, "RAM %", &mut draft.alert_ram, "90");
                });
                ui.columns(2, |cols| {
                    field(&mut cols[0], &self.theme, "Disco %", &mut draft.alert_disk, "90");
                    field(
                        &mut cols[1],
                        &self.theme,
                        "Carga × núcleos",
                        &mut draft.alert_load,
                        "1.0",
                    );
                });

                if draft.is_editing() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(t("Claves conocidas en known_hosts"))
                            .small()
                            .color(self.theme.muted),
                    );
                    for line in draft.known_keys_lines() {
                        ui.label(RichText::new(line).small().monospace().color(self.theme.text));
                    }
                    if let Some(error) = &draft.known_hosts_error {
                        ui.label(RichText::new(error).small().color(self.theme.red));
                    }
                }

                if let Some(error) = &draft.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).small().color(self.theme.red));
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        action = Some(HostEditorAction::Cancel);
                    }
                    if draft.is_editing() && ui.button(t("Eliminar")).clicked() {
                        action = Some(HostEditorAction::Delete);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(
                                RichText::new(t("Guardar")).color(Color32::BLACK),
                            ))
                            .clicked()
                        {
                            action = Some(HostEditorAction::Save);
                        }
                        let _ = accent;
                    });
                });
            });

        match action {
            None => self.draft = Some(draft),
            Some(HostEditorAction::Cancel) => {}
            Some(HostEditorAction::Delete) => {
                self.pending_delete = self
                    .hosts
                    .iter()
                    .find(|host| Some(&host.id) == draft.editing.as_ref())
                    .cloned();
            }
            Some(HostEditorAction::Save) => {
                if let Some(error) = jump_cycle_error(
                    &self.hosts,
                    draft.editing.as_deref(),
                    draft.jump_host_id.as_deref(),
                ) {
                    draft.error = Some(error);
                    self.draft = Some(draft);
                    return;
                }
                let result = if draft.is_editing() {
                    draft.update_command().map_err(|error| error.to_string()).and_then(|command| {
                        self.application
                            .dispatch(command)
                            .map(|_| ())
                            .map_err(|error| error.to_string())
                    })
                } else {
                    draft.create_command().map_err(|error| error.to_string()).and_then(|command| {
                        self.application
                            .dispatch(command)
                            .map(|_| ())
                            .map_err(|error| error.to_string())
                    })
                };
                match result {
                    Ok(()) => {
                        self.reload_hosts();
                        self.info(t("Host guardado."));
                    }
                    Err(error) => {
                        draft.error = Some(error);
                        self.draft = Some(draft);
                    }
                }
            }
        }
    }

    fn render_profile_editor(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.profile_editor.take() else {
            return;
        };
        let accent = theme::accent_from_hex(&draft.accent);
        let (hover, active, _soft) = theme::accent_variants(accent);
        let preview_url = if draft.has_local_avatar() {
            Some(format!("file://{}", draft.avatar_local.trim()))
        } else {
            draft.gravatar_url()
        };
        let mut kind = self.theme.kind;
        let mut size = self.theme.font_size;
        let mut language = self.language;
        let mut action = None;
        let mut crop_requested = false;
        let mut reset_requested = false;
        egui::Window::new(t("Tu perfil"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(430.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = ui.add(egui::Button::new(t("✕")).frame(false));
                    close.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Button,
                            true,
                            "Cerrar el editor de perfil",
                        )
                    });
                    if close.on_hover_text(t("Cerrar")).clicked() {
                        action = Some(false);
                    }
                });
                ui.horizontal(|ui| {
                    theme::avatar(
                        ui,
                        preview_url.as_deref(),
                        &theme::initials(&draft.name),
                        accent,
                        64.0,
                    );
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&draft.name).strong().size(17.0));
                        ui.label(
                            RichText::new(if draft.email.trim().is_empty() {
                                "sin email".to_owned()
                            } else {
                                draft.email.clone()
                            })
                            .small()
                            .color(self.theme.muted),
                        );
                        if draft.has_local_avatar() {
                            let name = Path::new(draft.avatar_local.trim())
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("avatar local");
                            ui.label(
                                RichText::new(format!("avatar local: {name}"))
                                    .small()
                                    .color(hover),
                            );
                        }
                    });
                });
                ui.add_space(8.0);
                let name_field = field(ui, &self.theme, "Nombre", &mut draft.name, "Tu nombre");
                if self.profile_focus_pending {
                    name_field.request_focus();
                    self.profile_focus_pending = false;
                }
                field(ui, &self.theme, "Email para Gravatar", &mut draft.email, "tu@email.com");
                field(ui, &self.theme, "Color de acento", &mut draft.accent, "#2dd4bf");
                ui.add_space(6.0);
                ui.checkbox(
                    &mut draft.use_gravatar,
                    "Permitir Gravatar (envía el hash MD5 del email)",
                )
                .on_hover_text(
                    "Si lo desactivas, Arka nunca construye la URL de Gravatar y usa tus iniciales o el avatar local.",
                );
                ui.add_space(4.0);
                field(
                    ui,
                    &self.theme,
                    "Avatar local (ruta absoluta)",
                    &mut draft.avatar_local,
                    "/home/tu/foto.png",
                );
                ui.horizontal(|ui| {
                    if ui.button(t("Quitar avatar")).on_hover_text(t("Volver a iniciales o Gravatar")).clicked()
                    {
                        draft.avatar_local.clear();
                    }
                    if ui
                        .button("Recortar cuadrado")
                        .on_hover_text(t("Recorta al centro y guarda 256×256"))
                        .clicked()
                    {
                        crop_requested = true;
                    }
                    ui.label(
                        RichText::new(t("png, jpg, webp o gif · máx. 2 MiB"))
                            .small()
                            .color(self.theme.muted),
                    );
                });
                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new(t("Apariencia")).strong());
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("appearance-theme")
                        .selected_text(kind.label())
                        .show_ui(ui, |ui| {
                            for option in theme::ThemeKind::ALL {
                                ui.selectable_value(&mut kind, option, option.label());
                            }
                        });
                    egui::ComboBox::from_id_salt("appearance-font")
                        .selected_text(format!("{size} px"))
                        .show_ui(ui, |ui| {
                            for option in theme::FONT_SIZE_CHOICES {
                                ui.selectable_value(&mut size, option, format!("{option} px"));
                            }
                        });
                    egui::ComboBox::from_id_salt("appearance-language")
                        .selected_text(language.label())
                        .show_ui(ui, |ui| {
                            for option in Lang::ALL {
                                ui.selectable_value(&mut language, option, option.label());
                            }
                        });
                });
                ui.label(
                    RichText::new(
                        "El tema y el tamaño se guardan al instante y afectan a la interfaz y al texto monoespaciado.",
                    )
                    .small()
                    .color(self.theme.muted),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    theme::chip(ui, &draft.accent, hover);
                    if ui
                        .button("Exportar perfil")
                        .on_hover_text(t("Escribe profile-export.json en el directorio de datos"))
                        .clicked()
                    {
                        self.export_profile();
                    }
                    if ui
                        .button("Importar perfil")
                        .on_hover_text(t("Lee profile-export.json del directorio de datos"))
                        .clicked()
                    {
                        self.import_profile();
                    }
                });
                if let Some(error) = self.profile_avatar_error.as_deref() {
                    announce_error(ui, &self.theme, error);
                } else if let Some(error) = &draft.error {
                    announce_error(ui, &self.theme, error);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        action = Some(false);
                    }
                    if ui
                        .button("Repetir onboarding")
                        .on_hover_text(t("Vuelve a ver el asistente sin borrar tu perfil"))
                        .clicked()
                    {
                        reset_requested = true;
                        action = Some(false);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::accent_button(ui, "Guardar perfil", accent).clicked() {
                            action = Some(true);
                        }
                    });
                });
            });

        if crop_requested {
            self.crop_local_avatar(&mut draft);
        }

        let language_changed = language != self.language;
        if language_changed {
            self.language = language;
            i18n::set_lang(language);
        }

        if kind != self.theme.kind || size != self.theme.font_size || language_changed {
            self.theme.set_kind(kind);
            self.theme.set_font_size(size);
            theme::apply(ctx, &self.theme);
            match theme::UiSettings::from_theme(self.theme)
                .with_active_profile(self.active_profile.map(|id| id.to_string()))
                .with_language(self.language)
                .save(&self.data_dir)
            {
                Ok(()) => self.info(t("Apariencia actualizada.")),
                Err(error) => self.error(format!("No se pudo guardar la apariencia: {error}")),
            }
        }

        // «Repetir onboarding» keeps the stored profile: it only reopens the
        // assistant, prefilled from the saved data (ARK-410).
        if reset_requested {
            self.onboarding_reset.request();
        }
        if self.onboarding_reset.take() {
            if let Some(profile) = self.profile.clone() {
                self.onboarding = Some(OnboardingReset::reopen(&profile));
                self.profile_editor = None;
                self.profile_avatar_error = None;
                self.info(t("Onboarding reabierto; tu perfil sigue guardado."));
            }
            return;
        }

        match action {
            None => self.profile_editor = Some(draft),
            Some(false) => {}
            Some(true) => self.save_profile_draft(draft, active),
        }
    }

    /// Persists the editor draft and its avatar options, caching the local image
    /// first (ARK-402/403/404).
    fn save_profile_draft(&mut self, mut draft: ProfileDraft, _accent_active: Color32) {
        if !draft.validate_current() {
            self.profile_avatar_error = draft.error.clone();
            self.profile_editor = Some(draft);
            return;
        }

        let result: Result<ProfileId, arka_application::ApplicationError> =
            if self.profile_create_pending {
                self.application.dispatch(CreateProfile {
                    name: draft.name.clone(),
                    email: Some(draft.email.clone()).filter(|email| !email.trim().is_empty()),
                    accent_hex: Some(draft.accent.clone()),
                })
            } else {
                self.application.dispatch(draft.command())
            };
        match result {
            Ok(id) => {
                if self.profile_create_pending {
                    self.profile_create_pending = false;
                    self.active_profile = Some(id);
                    self.reload_profiles();
                    let _ = theme::UiSettings::from_theme(self.theme)
                        .with_active_profile(Some(id.to_string()))
                        .with_language(self.language)
                        .save(&self.data_dir);
                }
            }
            Err(error) => {
                draft.error = Some(error.to_string());
                self.profile_editor = Some(draft);
                return;
            }
        }

        let local = draft.avatar_local.trim().to_owned();
        let (local_path, cache_path) = if local.is_empty() {
            (None, None)
        } else {
            match self.profile.clone() {
                Some(profile) => match cache_local_avatar(&self.data_dir, &profile.id, &local) {
                    Ok(cache) => (Some(local.clone()), Some(cache)),
                    Err(error) => {
                        draft.error = Some(error.clone());
                        self.profile_avatar_error = Some(error);
                        self.profile_editor = Some(draft);
                        return;
                    }
                },
                None => {
                    draft.error = Some("Guarda el perfil antes de elegir un avatar.".to_owned());
                    self.profile_editor = Some(draft);
                    return;
                }
            }
        };

        match self.application.dispatch(UpdateProfileAvatar {
            local_path,
            cache_path,
            use_gravatar: draft.use_gravatar,
        }) {
            Ok(()) => {
                self.profile_avatar_error = None;
                self.reload_profile();
                self.info(t("Perfil actualizado."));
            }
            Err(error) => {
                draft.error = Some(error.to_string());
                self.profile_editor = Some(draft);
            }
        }
    }

    fn render_delete_confirm(&mut self, ctx: &egui::Context) {
        let Some(host) = self.pending_delete.clone() else {
            return;
        };
        let mut close = false;
        let mut confirm = false;
        egui::Window::new(t("Eliminar host"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(
                    RichText::new(format!(
                        "¿Eliminar «{}»? También se borrará su contraseña guardada.",
                        host.name
                    ))
                    .color(self.theme.text),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        close = true;
                    }
                    if ui.button(t("Eliminar")).clicked() {
                        confirm = true;
                    }
                });
            });

        if confirm {
            match host.id.parse::<HostId>() {
                Ok(id) => {
                    if let Err(error) = self.application.dispatch(DeleteHost { id }) {
                        self.error(error.to_string());
                    } else {
                        self.info(t("Host eliminado."));
                    }
                }
                Err(_) => self.error(t("Identificador de host inválido.")),
            }
            self.pending_delete = None;
            self.draft = None;
            self.reload_hosts();
        } else if close {
            self.pending_delete = None;
        }
    }

    /// One confirmation for the whole bulk selection, listing what disappears.
    fn render_bulk_delete_confirm(&mut self, ctx: &egui::Context) {
        if !self.pending_bulk_delete {
            return;
        }
        let hosts = self.selected_views();
        if hosts.is_empty() {
            self.pending_bulk_delete = false;
            return;
        }
        let mut close = false;
        let mut confirm = false;
        egui::Window::new(t("Eliminar hosts"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(
                    RichText::new(format!(
                        "¿Eliminar {}? También se borrarán sus contraseñas guardadas.",
                        hosts_label(hosts.len())
                    ))
                    .color(self.theme.text),
                );
                ui.add_space(6.0);
                for host in hosts.iter().take(8) {
                    ui.label(
                        RichText::new(format!("• {} · {}", host.name, host.endpoint()))
                            .small()
                            .color(self.theme.muted),
                    );
                }
                if hosts.len() > 8 {
                    ui.label(
                        RichText::new(format!("… y {} más", hosts.len() - 8))
                            .small()
                            .color(self.theme.muted),
                    );
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        close = true;
                    }
                    if ui.button(t("Eliminar")).clicked() {
                        confirm = true;
                    }
                });
            });

        if confirm {
            self.bulk_delete_selected();
        } else if close {
            self.pending_bulk_delete = false;
        }
    }

    /// Moves the bulk selection to a group typed by the user.
    fn render_bulk_group(&mut self, ctx: &egui::Context) {
        if !self.bulk_move_open {
            return;
        }
        let count = self.selected_hosts.len();
        let palette = self.theme;
        let mut close = false;
        let mut confirm = false;
        egui::Window::new(t("Mover a grupo"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(
                    RichText::new(format!(
                        "Mueve {} al grupo indicado. Usa A/B para anidar hasta tres niveles.",
                        hosts_label(count)
                    ))
                    .small()
                    .color(palette.muted),
                );
                ui.add_space(6.0);
                field(ui, &palette, "Grupo", &mut self.bulk_group, "AWS/producción");
                ui.label(
                    RichText::new(t("Vacío quita el grupo y los deja en «Sin grupo»."))
                        .small()
                        .color(palette.muted),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Cancelar")).clicked() {
                        close = true;
                    }
                    if ui.button(t("Mover")).clicked() {
                        confirm = true;
                    }
                });
            });

        if confirm {
            self.bulk_move_selected();
        } else if close {
            self.bulk_move_open = false;
        }
    }

    fn render_startup_warning(&mut self, ui: &mut Ui) {
        if let Some(path) = startup_warning_banner(ui, &self.theme, &mut self.startup_warnings) {
            ui.ctx().copy_text(path);
            self.info(t("Ruta del respaldo copiada al portapapeles."));
        }
    }

    fn render_toast(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else {
            return;
        };
        let color = if toast.error { self.theme.red } else { self.theme.green };
        egui::Area::new(egui::Id::unique("arka-toast"))
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-18.0, -18.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 36))
                    .corner_radius(10)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.label(RichText::new(&toast.text).color(self.theme.text));
                    });
            });
    }
}

impl eframe::App for ArkaApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.theme.bg.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_dropped_files(&ctx);
        self.poll_host_key_prompts();
        self.poll_auth_prompts();
        if self.profile.is_some() {
            self.handle_shortcuts(&ctx);
        }
        let mut cwds = Vec::new();
        for tab in &mut self.tabs {
            cwds.extend(tab.poll_events());
        }
        if let Some(message) = take_bell_notification(&mut self.tabs, self.active) {
            self.info(message);
        }
        let thresholds: HashMap<String, AlertThresholds> =
            self.hosts.iter().map(|host| (host.id.clone(), host.alert_thresholds)).collect();
        for tab in &mut self.tabs {
            tab.set_metrics_interval(self.metrics_interval_seconds);
            if let Some(thresholds) = tab.host_id.and_then(|id| thresholds.get(&id.to_string())) {
                tab.set_alert_thresholds(*thresholds);
            }
            tab.poll_metrics(&self.application, &ctx);
        }
        let summaries: Vec<(String, HostMetricsSummary)> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let host_id = tab.host_id?;
                let metrics = tab.metrics.latest.as_ref()?;
                Some((host_id.to_string(), HostMetricsSummary::from_metrics(metrics)))
            })
            .collect();
        for (host_id, summary) in summaries {
            self.host_metrics.insert(host_id, summary);
        }
        let git_updated = self.git.poll(&ctx);
        if git_updated {
            let summary = match (&self.git.target, &self.git.context) {
                (Some(GitTarget::Remote { host_id, .. }), Some(context)) => {
                    HostGitSummary::from_context(context)
                        .map(|summary| (host_id.to_string(), summary))
                }
                _ => None,
            };
            if let Some((host_id, summary)) = summary {
                self.host_git.insert(host_id, summary);
            }
        }

        if let Some(target) = self.active_git_target() {
            let force = !cwds.is_empty();
            self.git.refresh(&self.application, target, force);
        }

        if let Some(toast) = &self.toast {
            if toast.born.elapsed() > Duration::from_secs(5) {
                self.toast = None;
            }
        }

        self.render_startup_warning(ui);

        if self.profile.is_none() {
            self.render_onboarding(ui);
        } else {
            self.render_shell(ui);
        }

        self.poll_update();
        self.poll_voice();
        self.sync_gravatar();
        self.drain_tab_events(&ctx);
        self.render_modals(&ctx);
        self.render_toast(&ctx);
        self.persist_tabs();
        ctx.request_repaint_after(Duration::from_millis(450));
    }
}

enum HostAction {
    Connect(HostView),
    OpenFiles(HostView),
    Forwards(HostView),
    Edit(HostView),
    Duplicate(HostView),
    SetFavorite(HostView),
    Delete(HostView),
    ToggleSelect(String),
    Add,
    Local,
}

/// Action chosen in the bulk selection toolbar (ARK-107).
enum BulkAction {
    Favorite,
    Move,
    Delete,
}

enum HostEditorAction {
    Cancel,
    Save,
    Delete,
}

enum SnippetAction {
    Insert(SnippetView),
    Edit(SnippetView),
    Delete(SnippetView),
    Add,
}

enum SnippetEditorAction {
    Cancel,
    Save,
    Delete,
}

/// Consumes every pending bell and returns at most one toast message.
///
/// Bells from the active tab are acknowledged silently so a visible terminal
/// never notifies about itself. When several background tabs ring in the same
/// frame only the first one is announced, keeping one toast per frame.
fn take_bell_notification(tabs: &mut [SessionTab], active: Option<usize>) -> Option<String> {
    let mut message = None;
    for (index, tab) in tabs.iter_mut().enumerate() {
        if !tab.bell {
            continue;
        }
        tab.bell = false;
        if message.is_none() && active != Some(index) {
            message = Some(format!("El terminal «{}» pide atención", tab.title));
        }
    }
    message
}

fn append_snippet(input: &mut String, command: &str) {
    if !input.is_empty() && !input.ends_with(char::is_whitespace) {
        input.push(' ');
    }
    input.push_str(command);
}

/// Unique `{{variable}}` names in the order they first appear.
fn snippet_variables(command: &str) -> Vec<String> {
    let mut variables = Vec::new();
    let mut rest = command;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let name = after[..end].trim();
        if !name.is_empty() && !variables.iter().any(|existing| existing == name) {
            variables.push(name.to_owned());
        }
        rest = &after[end + 2..];
    }
    variables
}

fn render_snippet(command: &str, values: &[(String, String)]) -> String {
    let mut rendered = command.to_owned();
    for (name, value) in values {
        rendered = rendered.replace(&format!("{{{{{name}}}}}"), value);
    }
    rendered
}

fn first_line(text: &str) -> String {
    let line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
    if line.chars().count() > 80 {
        let mut short: String = line.chars().take(79).collect();
        short.push('…');
        short
    } else {
        line.to_owned()
    }
}

#[allow(clippy::too_many_arguments)] // mirrors the sidebar render state
fn group_nodes(
    ui: &mut Ui,
    nodes: &[GroupNode],
    accent: Color32,
    palette: &theme::Theme,
    selecting: bool,
    selected: &BTreeSet<String>,
    reasons: &HashMap<String, String>,
    host_git: &HashMap<String, HostGitSummary>,
    host_metrics: &HashMap<String, HostMetricsSummary>,
    action: &mut Option<HostAction>,
) {
    for node in nodes {
        egui::CollapsingHeader::new(format!("{} ({})", node.label(), node.count))
            .id_salt(("host-group", node.key()))
            .default_open(true)
            .show(ui, |ui| {
                for host in &node.hosts {
                    if let Some(selected_action) = host_card(
                        ui,
                        host,
                        accent,
                        palette,
                        selecting,
                        selected.contains(&host.id),
                        reasons.get(&host.id).map(String::as_str),
                        host_git.get(&host.id),
                        host_metrics.get(&host.id),
                    ) {
                        *action = Some(selected_action);
                    }
                }
                group_nodes(
                    ui,
                    &node.children,
                    accent,
                    palette,
                    selecting,
                    selected,
                    reasons,
                    host_git,
                    host_metrics,
                    action,
                );
            });
    }
}

fn snippet_card(
    ui: &mut Ui,
    snippet: &SnippetView,
    palette: &theme::Theme,
) -> Option<SnippetAction> {
    let mut action = None;
    let card = Frame::new().fill(palette.card).corner_radius(10).inner_margin(10).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(&snippet.name).strong());
                ui.label(
                    RichText::new(first_line(&snippet.command))
                        .small()
                        .monospace()
                        .color(palette.muted),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button(t("Insertar")).clicked() {
                    action = Some(SnippetAction::Insert(snippet.clone()));
                }
            });
        });
        if !snippet.tags.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for tag in &snippet.tags {
                    theme::chip(ui, tag, theme::tag_color(tag));
                }
            });
        }
    });

    card.response.context_menu(|ui| {
        if ui.button(t("Insertar")).clicked() {
            action = Some(SnippetAction::Insert(snippet.clone()));
        }
        if ui.button(t("Editar")).clicked() {
            action = Some(SnippetAction::Edit(snippet.clone()));
        }
        if ui.button(t("Eliminar")).clicked() {
            action = Some(SnippetAction::Delete(snippet.clone()));
        }
    });
    action
}

#[allow(clippy::too_many_arguments)] // one flat call keeps the sidebar readable
fn host_card(
    ui: &mut Ui,
    host: &HostView,
    accent: Color32,
    palette: &theme::Theme,
    selecting: bool,
    selected: bool,
    reason: Option<&str>,
    git_summary: Option<&HostGitSummary>,
    metrics_summary: Option<&HostMetricsSummary>,
) -> Option<HostAction> {
    let mut action = None;
    let card = Frame::new().fill(palette.card).corner_radius(10).inner_margin(10).show(ui, |ui| {
        ui.horizontal(|ui| {
            if selecting {
                let mut checked = selected;
                if ui.checkbox(&mut checked, t("")).changed() {
                    action = Some(HostAction::ToggleSelect(host.id.clone()));
                }
            }
            theme::avatar(ui, None, &theme::initials(&host.name), accent, 30.0);
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 96.0).max(120.0));
                ui.label(RichText::new(&host.name).strong());
                ui.add(
                    egui::Label::new(
                        RichText::new(host.endpoint()).small().monospace().color(palette.muted),
                    )
                    .truncate(),
                );
                if let Some(reason) = reason {
                    ui.label(
                        RichText::new(format!("coincide por {reason}"))
                            .small()
                            .color(palette.muted),
                    );
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !selecting && ui.small_button(t("Conectar")).clicked() {
                    action = Some(HostAction::Connect(host.clone()));
                }
                let (star, hint) = if host.favorite {
                    ("★", "Quitar favorito")
                } else {
                    ("☆", "Marcar como favorito")
                };
                if ui.small_button(star).on_hover_text(hint).clicked() {
                    action = Some(HostAction::SetFavorite(host.clone()));
                }
            });
        });
        if !host.tags.is_empty() || host.group.is_some() {
            ui.horizontal_wrapped(|ui| {
                if let Some(group) = &host.group {
                    theme::chip(ui, group, accent);
                }
                for tag in &host.tags {
                    theme::chip(ui, tag, theme::tag_color(tag));
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(host.auth_label()).small().color(palette.muted));
            if host.has_password {
                theme::chip(ui, "secreto guardado", palette.green);
            }
            if let Some(summary) = git_summary {
                let color = if summary.dirty { palette.amber } else { palette.green };
                let _ = ui
                    .scope(|ui| theme::chip(ui, &summary.chip_label(), color))
                    .response
                    .on_hover_text(summary.tooltip());
            }
            if let Some(summary) = metrics_summary {
                for (label, value) in [
                    (summary.cpu_label(), summary.cpu_percent),
                    (summary.ram_label(), summary.memory_percent),
                ] {
                    let _ = ui
                        .scope(|ui| theme::chip(ui, &label, theme::load_color(value)))
                        .response
                        .on_hover_text(summary.tooltip());
                }
            }
        });
    });

    if !selecting && card.response.double_clicked() {
        action = Some(HostAction::Connect(host.clone()));
    }
    card.response.context_menu(|ui| {
        if ui.button(t("Conectar")).clicked() {
            action = Some(HostAction::Connect(host.clone()));
        }
        let favorite_label = if host.favorite { "Quitar favorito" } else { "Favorito" };
        if ui.button(favorite_label).clicked() {
            action = Some(HostAction::SetFavorite(host.clone()));
        }
        if ui.button(t("Archivos")).clicked() {
            action = Some(HostAction::OpenFiles(host.clone()));
        }
        if ui.button(t("Reenvíos")).clicked() {
            action = Some(HostAction::Forwards(host.clone()));
        }
        if ui.button(t("Editar")).clicked() {
            action = Some(HostAction::Edit(host.clone()));
        }
        if ui.button(t("Duplicar")).clicked() {
            action = Some(HostAction::Duplicate(host.clone()));
        }
        if ui.button(t("Eliminar")).clicked() {
            action = Some(HostAction::Delete(host.clone()));
        }
    });
    action
}

fn field(
    ui: &mut Ui,
    palette: &theme::Theme,
    label: &str,
    value: &mut String,
    hint: &str,
) -> egui::Response {
    ui.label(RichText::new(label).small().color(palette.muted));
    ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(f32::INFINITY))
}

/// Announces a profile error next to the form with a readable, high-contrast
/// label (AccessKit exposes it as text for screen readers).
fn announce_error(ui: &mut Ui, palette: &theme::Theme, message: &str) {
    ui.label(RichText::new(format!("Error: {message}")).small().color(palette.red));
}

type GravatarFetch = (String, Result<Vec<u8>, String>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct GravatarRequest {
    profile_id: String,
    url: String,
}

#[derive(Default)]
struct GravatarCache {
    attempted: BTreeSet<String>,
    rx: Option<Receiver<GravatarFetch>>,
}

fn gravatar_cache_path(data_dir: &Path, profile_id: &str) -> PathBuf {
    data_dir.join("avatars").join(format!("gravatar-{profile_id}.img"))
}

fn avatar_size_allowed(size: u64) -> bool {
    size <= MAX_AVATAR_BYTES
}

fn content_length_allowed(header: Option<&str>) -> bool {
    match header {
        None => true,
        Some(value) => value.trim().parse::<u64>().is_ok_and(|length| length <= MAX_AVATAR_BYTES),
    }
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn gravatar_request(
    profile: &ProfileView,
    attempted: &BTreeSet<String>,
    cached: bool,
) -> Option<GravatarRequest> {
    if !profile.use_gravatar
        || profile.avatar_local.is_some()
        || cached
        || attempted.contains(&profile.id)
    {
        return None;
    }
    let url = profile.avatar_url.as_deref()?;
    if !is_http_url(url) {
        return None;
    }
    Some(GravatarRequest { profile_id: profile.id.clone(), url: url.to_owned() })
}

fn center_crop(width: u32, height: u32) -> (u32, u32, u32) {
    let side = width.min(height);
    ((width - side) / 2, (height - side) / 2, side)
}

fn cropped_avatar(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if !avatar_size_allowed(bytes.len() as u64) {
        return Err("El avatar supera el límite de 2 MiB.".to_owned());
    }
    let image = image::load_from_memory(bytes)
        .map_err(|error| format!("No se pudo decodificar el avatar: {error}"))?;
    let (x, y, side) = center_crop(image.width(), image.height());
    if side == 0 {
        return Err("El avatar no tiene tamaño válido.".to_owned());
    }
    let cropped = image.crop_imm(x, y, side, side).resize_exact(
        CROP_SIDE,
        CROP_SIDE,
        image::imageops::FilterType::Lanczos3,
    );
    let mut out = Vec::new();
    cropped
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|error| format!("No se pudo codificar el avatar: {error}"))?;
    Ok(out)
}

fn fetch_gravatar_bytes(url: &str) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent =
        ureq::Agent::config_builder().timeout_global(Some(GRAVATAR_TIMEOUT)).build().into();
    let mut response = agent.get(url).call().map_err(|error| error.to_string())?;
    let length = response.headers().get("content-length").and_then(|value| value.to_str().ok());
    if !content_length_allowed(length) {
        return Err("El avatar de Gravatar supera el límite de 2 MiB.".to_owned());
    }
    let bytes = response.body_mut().read_to_vec().map_err(|error| error.to_string())?;
    if !avatar_size_allowed(bytes.len() as u64) {
        return Err("El avatar de Gravatar supera el límite de 2 MiB.".to_owned());
    }
    Ok(bytes)
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("No se pudo crear {}: {error}", parent.display()))?;
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, bytes)
        .map_err(|error| format!("No se pudo escribir {}: {error}", temporary.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, path)
        .map_err(|error| format!("No se pudo guardar {}: {error}", path.display()))
}

/// Copies a local avatar into `<data_dir>/avatars/<profile>.<ext>` with an
/// atomic rename and `0600` permissions. Returns the cached path.
fn cache_local_avatar(data_dir: &Path, profile_id: &str, source: &str) -> Result<String, String> {
    let source_path = Path::new(source);
    let extension = source_path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "png".to_owned());
    let dir = data_dir.join("avatars");
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("No se pudo crear {}: {error}", dir.display()))?;
    let bytes =
        std::fs::read(source_path).map_err(|error| format!("No se pudo leer {source}: {error}"))?;
    let target = dir.join(format!("{profile_id}.{extension}"));
    let temporary = dir.join(format!(".{profile_id}.{extension}.tmp"));
    std::fs::write(&temporary, &bytes)
        .map_err(|error| format!("No se pudo escribir {}: {error}", temporary.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, &target)
        .map_err(|error| format!("No se pudo guardar {}: {error}", target.display()))?;
    Ok(target.display().to_string())
}

fn write_profile_document(path: &Path, document: &ProfileDocument) -> Result<(), String> {
    let json = serde_json::to_string_pretty(document)
        .map_err(|error| format!("JSON inválido: {error}"))?;
    std::fs::write(path, json).map_err(|error| format!("{error}"))
}

fn read_profile_document(path: &Path) -> Result<ProfileDocument, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("JSON inválido: {error}"))
}

/// Extracts the backup path from a database-recovery warning.
#[must_use]
fn warning_backup_path(warning: &str) -> Option<&str> {
    warning
        .split_once("se conservó en ")
        .map(|(_, path)| path.trim().trim_end_matches('.').trim())
        .filter(|path| !path.is_empty())
}

fn dismiss_startup_warning(warnings: &mut Vec<String>) {
    if !warnings.is_empty() {
        warnings.remove(0);
    }
}

/// Renders the first startup warning and returns the backup path when the user
/// asks to copy it. Returns `None` when there is nothing to show.
fn startup_warning_banner(
    ui: &mut Ui,
    palette: &theme::Theme,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let warning = warnings.first()?.clone();
    let path = warning_backup_path(&warning).map(str::to_owned);
    let mut copy = None;
    let mut dismiss = false;

    egui::Panel::top("startup-warning").show(ui, |ui| {
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                palette.amber.r(),
                palette.amber.g(),
                palette.amber.b(),
                30,
            ))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Aviso")).small().strong().color(palette.amber));
                    ui.label(RichText::new(&warning).small().color(palette.text));
                    if let Some(path) = &path {
                        ui.label(RichText::new(path).small().monospace().color(palette.muted));
                        if ui.small_button(t("Ver copia")).clicked() {
                            copy = Some(path.clone());
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button(t("Entendido")).clicked() {
                            dismiss = true;
                        }
                    });
                });
            });
    });

    if dismiss {
        dismiss_startup_warning(warnings);
    }
    copy
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::mpsc};

    use arka_domain::{GitContext, SessionId};

    use super::*;

    fn tab(host_id: Option<HostId>, cwd: Option<&str>) -> SessionTab {
        let (_sender, receiver) = mpsc::channel();
        let mut tab = SessionTab::new(
            SessionId::new(),
            host_id,
            "sesión".into(),
            "destino".into(),
            receiver,
            24,
            80,
        );
        tab.cwd = cwd.map(PathBuf::from);
        tab
    }

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!("arka-ui-{label}-{}-{nanos}", std::process::id()))
    }

    fn host(id: &str, name: &str) -> HostView {
        HostView {
            id: id.to_owned(),
            name: name.to_owned(),
            hostname: "example.com".into(),
            port: 22,
            username: "root".into(),
            auth_kind: "agent".into(),
            key_path: None,
            tags: Vec::new(),
            group: None,
            jump_host_id: None,
            shell_enabled: true,
            alert_thresholds: AlertThresholds::default(),
            has_password: false,
            favorite: false,
            updated_at: String::new(),
        }
    }

    #[test]
    fn tab_snapshot_roundtrips_local_and_remote_tabs() {
        let remote = HostId::new();
        let mut local = tab(None, None);
        local.title = "Terminal local".into();
        let mut ssh = tab(Some(remote), Some("/home/remote/project"));
        ssh.title = "Producción | web".into();

        let snapshots = snapshot_tabs(&[local, ssh]);
        let text = render_tab_snapshot(&snapshots);

        assert!(text.contains("tab=local|Terminal local"));
        assert!(text.contains(&format!("tab=host|{remote}|Producción | web")));
        assert_eq!(parse_tabs(&text), snapshots);
        assert!(!text.contains("/home/remote/project"), "el cwd remoto no se persiste");
    }

    #[test]
    fn tab_snapshot_ignores_corrupt_lines_and_caps_restore() {
        let text = "basura\n\
                    tab=local|Terminal local\n\
                    tab=host||sin-id\n\
                    =otra basura\n";
        let parsed = parse_tabs(text);
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].local);
        assert_eq!(parsed[0].title, "Terminal local");

        let many: String =
            (0..MAX_RESTORE_TABS + 5).map(|index| format!("tab=local|tab {index}\n")).collect();
        assert_eq!(parse_tabs(&many).len(), MAX_RESTORE_TABS);
    }

    #[test]
    fn tabs_file_roundtrips_and_missing_file_is_empty() {
        let dir = unique_dir("tabs-roundtrip");
        let snapshots = vec![
            TabSnapshot { host_id: None, title: "Terminal local".into(), local: true },
            TabSnapshot {
                host_id: Some(HostId::new().to_string()),
                title: "Remoto".into(),
                local: false,
            },
        ];
        save_tabs(&dir, &snapshots).expect("guardar tabs");
        assert_eq!(load_tabs(&dir), snapshots);

        let missing = unique_dir("tabs-missing");
        assert!(load_tabs(&missing).is_empty());

        std::fs::write(dir.join(TABS_FILE), "archivo corrupto\n").expect("escribir corrupto");
        assert!(load_tabs(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_restore_skips_unknown_hosts_with_a_warning() {
        let known = HostId::new();
        let unknown = HostId::new();
        let hosts = vec![host(&known.to_string(), "Casa")];
        let snapshots = vec![
            TabSnapshot { host_id: None, title: "Local".into(), local: true },
            TabSnapshot { host_id: Some(known.to_string()), title: "Casa".into(), local: false },
            TabSnapshot {
                host_id: Some(unknown.to_string()),
                title: "Perdido".into(),
                local: false,
            },
            TabSnapshot { host_id: Some("no-es-uuid".into()), title: "Roto".into(), local: false },
        ];

        let (targets, warnings) = plan_restore(&snapshots, &hosts);

        assert_eq!(targets, vec![RestoreTarget::Local, RestoreTarget::Remote(known)]);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("Perdido"));
        assert!(warnings[0].contains("el host ya no existe"));
        assert!(warnings[1].contains("Roto"));
    }

    #[test]
    fn palette_filter_is_case_insensitive_and_keeps_order() {
        let actions = vec![
            PaletteAction::NewLocal,
            PaletteAction::SplitRight,
            PaletteAction::SplitDown,
            PaletteAction::CloseTab,
        ];

        let filtered = filter_actions("DIVIDIR", &actions);
        assert_eq!(filtered, vec![PaletteAction::SplitRight, PaletteAction::SplitDown]);

        assert_eq!(filter_actions("  nueva  ", &actions), vec![PaletteAction::NewLocal]);
        assert!(filter_actions("no-existe", &actions).is_empty());
        assert_eq!(filter_actions("", &actions), actions, "sin filtro se mantiene el orden");
    }

    #[test]
    fn palette_filter_matches_host_labels() {
        let actions = vec![
            PaletteAction::NewLocal,
            PaletteAction::ConnectHost { id: "1".into(), label: "Conectar: Producción".into() },
        ];
        assert_eq!(filter_actions("producción", &actions), vec![actions[1].clone()]);
    }

    fn flatten_shape(shape: egui::Shape, out: &mut Vec<egui::Shape>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.into_iter().for_each(|s| flatten_shape(s, out)),
            other => out.push(other),
        }
    }

    /// Runs the startup banner headlessly for one frame and returns its shapes.
    fn banner_shapes(warnings: &mut Vec<String>) -> Vec<egui::Shape> {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ =
                startup_warning_banner(ui, &theme::Theme::of(theme::ThemeKind::Oscuro), warnings);
        });
        let mut shapes = Vec::new();
        for clipped in std::mem::take(&mut output.shapes) {
            flatten_shape(clipped.shape, &mut shapes);
        }
        output.drop_without_applying_deltas();
        shapes
    }

    fn has_text(shapes: &[egui::Shape], text: &str) -> bool {
        shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t) if t.galley.text() == text))
    }

    #[test]
    fn recovery_warning_exposes_the_backup_path() {
        let warning = "Se recuperó una base de datos corrupta. El archivo original se conservó en \
                       /tmp/arka.db.corrupt-1700000000.";
        assert_eq!(
            warning_backup_path(warning),
            Some("/tmp/arka.db.corrupt-1700000000"),
            "la ruta del respaldo debe poder mostrarse aparte"
        );
    }

    #[test]
    fn unrelated_warnings_have_no_backup_path() {
        assert!(warning_backup_path("El keyring no está disponible.").is_none());
        assert!(warning_backup_path("Se recuperó una base de datos corrupta.").is_none());
    }

    #[test]
    fn banner_shows_the_first_warning_and_its_backup_path() {
        let warning = "Se recuperó una base de datos corrupta. El archivo original se conservó en \
                       /tmp/arka.db.corrupt-1700000000.";
        let mut warnings = vec![warning.to_owned(), "otro aviso pendiente".to_owned()];

        let shapes = banner_shapes(&mut warnings);

        assert!(has_text(&shapes, warning), "el banner debe mostrar el primer aviso");
        assert!(!has_text(&shapes, "otro aviso pendiente"), "solo se muestra un aviso a la vez");
        assert!(has_text(&shapes, "/tmp/arka.db.corrupt-1700000000"));
        assert!(has_text(&shapes, "Ver copia"));
        assert!(has_text(&shapes, "Entendido"));
    }

    #[test]
    fn banner_is_invisible_without_warnings() {
        let mut warnings: Vec<String> = Vec::new();
        let shapes = banner_shapes(&mut warnings);
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(_))));
    }

    #[test]
    fn dismissing_a_warning_advances_to_the_next_one() {
        let mut warnings = vec!["primero".to_owned(), "segundo".to_owned()];
        dismiss_startup_warning(&mut warnings);
        assert_eq!(warnings, vec!["segundo".to_owned()]);

        dismiss_startup_warning(&mut warnings);
        assert!(warnings.is_empty(), "descartar el último aviso lo elimina");

        dismiss_startup_warning(&mut warnings);
        assert!(warnings.is_empty(), "descartar sin avisos es inocuo");
    }

    fn panel_with_context(target: GitTarget) -> GitPanel {
        GitPanel {
            target: Some(target),
            context: Some(WorkspaceContext::new("/tmp", None)),
            ..GitPanel::default()
        }
    }

    fn remote_target(host_id: HostId, path: &str) -> GitTarget {
        GitTarget::Remote { host_id, path: path.into() }
    }

    #[test]
    fn local_tab_uses_its_shell_cwd() {
        let target = tab_git_target(&tab(None, Some("/home/dev/app")));
        assert_eq!(target, Some(GitTarget::Local("/home/dev/app".into())));
    }

    #[test]
    fn remote_tab_carries_the_host_and_its_cwd() {
        let host_id = HostId::new();
        let target = tab_git_target(&tab(Some(host_id), Some("/srv/app")));
        assert_eq!(target, Some(remote_target(host_id, "/srv/app")));
        assert!(target.as_ref().is_some_and(GitTarget::is_remote));
    }

    #[test]
    fn remote_tab_without_osc7_falls_back_to_the_exec_home() {
        let host_id = HostId::new();
        let target = tab_git_target(&tab(Some(host_id), None));
        assert_eq!(
            target,
            Some(remote_target(host_id, ".")),
            "sin cwd remoto se inspecciona el home del exec"
        );
    }

    #[test]
    fn changing_the_target_discards_the_previous_context() {
        let mut panel = panel_with_context(GitTarget::Local("/local".into()));
        panel.error = Some("fallo previo".into());
        panel.pending = true;

        assert!(panel.adopt_target(&remote_target(HostId::new(), ".")));
        assert!(panel.context.is_none(), "una pestaña remota no debe mostrar el repo local");
        assert!(panel.error.is_none());
        assert!(!panel.pending, "la inspección anterior se descarta");
        assert!(panel.rx.is_none());
    }

    #[test]
    fn keeping_the_target_preserves_the_context() {
        let target = GitTarget::Local("/local".into());
        let mut panel = panel_with_context(target.clone());

        assert!(!panel.adopt_target(&target));
        assert!(panel.context.is_some());
    }

    #[test]
    fn an_inspected_target_is_only_repeated_with_force() {
        let target = GitTarget::Local("/local".into());
        let panel = panel_with_context(target.clone());

        assert!(!panel.should_start(&target, false));
        assert!(panel.should_start(&target, true));
    }

    #[test]
    fn a_target_with_an_error_is_retried_only_with_force() {
        let target = GitTarget::Local("/local".into());
        let mut panel = panel_with_context(target.clone());
        panel.context = None;
        panel.error = Some("git no disponible".into());

        assert!(!panel.should_start(&target, false));
        assert!(panel.should_start(&target, true));
    }

    #[test]
    fn an_uninspected_target_starts_right_away() {
        let panel = GitPanel::default();
        assert!(panel.should_start(&GitTarget::Local("/local".into()), false));
    }

    #[test]
    fn a_pending_inspection_is_never_started_twice() {
        let target = remote_target(HostId::new(), ".");
        let mut panel = panel_with_context(target.clone());
        panel.pending = true;

        assert!(!panel.should_start(&target, true));
    }

    #[test]
    fn editor_command_prefers_visual_then_editor_then_code() {
        assert_eq!(
            editor_command(Some("nvim -f"), Some("vi"), "/repo"),
            ("nvim".to_owned(), vec!["-f".to_owned(), "/repo".to_owned()])
        );
        assert_eq!(
            editor_command(None, Some("  code -n "), "/repo con espacios"),
            ("code".to_owned(), vec!["-n".to_owned(), "/repo con espacios".to_owned()])
        );
        assert_eq!(
            editor_command(None, None, "/repo"),
            ("code".to_owned(), vec!["/repo".to_owned()])
        );
    }

    #[test]
    fn append_snippet_separates_commands_with_a_space() {
        let mut input = String::from("echo hola");
        append_snippet(&mut input, "whoami");
        assert_eq!(input, "echo hola whoami");

        let mut empty = String::new();
        append_snippet(&mut empty, "pwd");
        assert_eq!(empty, "pwd");
    }

    #[test]
    fn first_line_skips_blank_lines_and_shortens_long_text() {
        assert_eq!(first_line("\n  git status --short\nexit"), "git status --short");
        let long = "x".repeat(100);
        let shortened = first_line(&long);
        assert_eq!(shortened.chars().count(), 80);
        assert!(shortened.ends_with('…'));
    }

    // --- Worktrees y submódulos (ARK-606/607) ------------------------------

    fn worktree(
        path: &str,
        branch: Option<&str>,
        head: Option<&str>,
        is_main: bool,
    ) -> GitWorktree {
        GitWorktree {
            path: path.into(),
            branch: branch.map(str::to_owned),
            head: head.map(str::to_owned),
            is_main,
        }
    }

    #[test]
    fn short_commit_keeps_seven_chars_and_trims() {
        assert_eq!(short_commit("0123456789abcdef"), "0123456");
        assert_eq!(short_commit("  abc1234  "), "abc1234");
        assert_eq!(short_commit("abc"), "abc");
        assert_eq!(short_commit(""), "");
    }

    #[test]
    fn worktree_row_shows_branch_main_and_detached_head() {
        let main = worktree("/repo", Some("main"), Some("0123456789abcdef"), true);
        assert_eq!(worktree_row(&main), "/repo · main · principal");

        let linked = worktree("/repo-wt", Some("feat/x"), None, false);
        assert_eq!(worktree_row(&linked), "/repo-wt · feat/x");

        let detached = worktree("/repo-detached", None, Some("0123456789abcdef"), false);
        assert_eq!(worktree_row(&detached), "/repo-detached · detached 0123456");

        let empty = worktree("/repo-vacio", Some("   "), None, false);
        assert_eq!(worktree_row(&empty), "/repo-vacio · detached");
    }

    #[test]
    fn submodule_status_label_is_spanish_and_distinguishes_pending() {
        let pending = GitSubmodule {
            path: "libs/x".into(),
            url: "https://example.com/x.git".into(),
            commit: "0123456789".into(),
            initialized: false,
        };
        let ready = GitSubmodule { initialized: true, ..pending.clone() };
        assert_eq!(submodule_status_label(&pending), "pendiente");
        assert_eq!(submodule_status_label(&ready), "inicializado");
    }

    #[test]
    fn validate_worktree_form_rejects_blank_and_nul() {
        assert!(validate_worktree_form("", "main", false).is_err(), "ruta vacía");
        assert!(validate_worktree_form("   ", "main", false).is_err(), "ruta en blanco");
        assert!(validate_worktree_form("/wt\0x", "main", false).is_err(), "NUL en la ruta");
        assert!(validate_worktree_form("/wt", "ma\0in", false).is_err(), "NUL en la rama");
    }

    #[test]
    fn validate_worktree_form_requires_a_branch_only_when_creating() {
        assert!(validate_worktree_form("/wt", "", true).is_err(), "crear sin rama");

        let request = validate_worktree_form(" /wt ", " feat/x ", true).expect("formulario válido");
        assert_eq!(request.path, "/wt");
        assert_eq!(request.branch.as_deref(), Some("feat/x"));

        let existing = validate_worktree_form("/wt", "  ", false).expect("rama opcional");
        assert_eq!(existing.path, "/wt");
        assert_eq!(existing.branch, None);
    }

    // --- Git en tarjeta de host (ARK-609) ---------------------------------

    #[test]
    fn host_git_summary_marks_dirty_repositories() {
        let clean = WorkspaceContext::new(
            "/srv/app",
            Some(GitContext::new("/srv/app", "main", Some("abc1234".into()), false, 0, 0)),
        );
        let summary = HostGitSummary::from_context(&clean).expect("contexto git");
        assert_eq!(summary.chip_label(), "main");
        assert!(summary.tooltip().contains("/srv/app"));

        let dirty = WorkspaceContext::new(
            "/srv/app",
            Some(GitContext::new("/srv/app", "feat/x", None, true, 0, 0)),
        );
        let summary = HostGitSummary::from_context(&dirty).expect("contexto git");
        assert_eq!(summary.chip_label(), "feat/x *");
        assert!(summary.tooltip().contains("sin commitear"));

        assert!(
            HostGitSummary::from_context(&WorkspaceContext::new("/tmp", None)).is_none(),
            "sin repositorio no hay resumen"
        );
    }

    #[test]
    fn snippet_variables_are_unique_and_ordered() {
        assert_eq!(snippet_variables("deploy {{app}} to {{env}} and {{app}}"), vec!["app", "env"]);
        assert!(snippet_variables("echo hola").is_empty());
        assert!(snippet_variables("{{}} {{  }}").is_empty());
    }

    #[test]
    fn render_snippet_replaces_every_occurrence() {
        let values =
            vec![("app".to_owned(), "api".to_owned()), ("env".to_owned(), "prod".to_owned())];
        assert_eq!(
            render_snippet("deploy {{app}} to {{env}}; restart {{app}}", &values),
            "deploy api to prod; restart api"
        );
    }

    #[test]
    fn bells_from_inactive_tabs_coalesce_into_one_toast() {
        let mut tabs = vec![tab(None, None), tab(None, None)];
        tabs[0].title = "uno".into();
        tabs[1].title = "dos".into();
        tabs[0].bell = true;
        tabs[1].bell = true;

        assert_eq!(
            take_bell_notification(&mut tabs, None),
            Some("El terminal «uno» pide atención".into()),
            "varias campanas en el mismo frame producen un solo aviso"
        );
        assert!(!tabs[0].bell && !tabs[1].bell, "las campanas se consumen al avisar");
    }

    #[test]
    fn an_active_tab_bell_is_cleared_without_a_toast() {
        let mut tabs = vec![tab(None, None)];
        tabs[0].bell = true;

        assert_eq!(take_bell_notification(&mut tabs, Some(0)), None);
        assert!(!tabs[0].bell, "la pestaña en foco no debe molestar");
    }

    #[test]
    fn a_later_bell_notifies_again() {
        let mut tabs = vec![tab(None, None)];
        tabs[0].title = "prod".into();

        tabs[0].bell = true;
        assert_eq!(
            take_bell_notification(&mut tabs, None),
            Some("El terminal «prod» pide atención".into())
        );

        tabs[0].bell = true;
        assert_eq!(
            take_bell_notification(&mut tabs, None),
            Some("El terminal «prod» pide atención".into()),
            "una campana nueva vuelve a avisar"
        );
    }

    #[test]
    fn no_bell_means_no_notification() {
        let mut tabs = vec![tab(None, None)];
        assert_eq!(take_bell_notification(&mut tabs, None), None);
    }

    #[test]
    fn splitting_needs_two_distinct_tabs() {
        assert_eq!(
            PaneLayout::split(SplitKind::Right, 0, 1, 2),
            Some(PaneLayout::Horizontal { secondary: 1 })
        );
        assert_eq!(
            PaneLayout::split(SplitKind::Down, 0, 1, 2),
            Some(PaneLayout::Vertical { secondary: 1 })
        );
        assert_eq!(
            PaneLayout::split(SplitKind::Right, 0, 0, 2),
            None,
            "una pestaña no puede dividirse consigo misma"
        );
        assert_eq!(PaneLayout::split(SplitKind::Right, 0, 2, 2), None, "candidato fuera de rango");
        assert_eq!(PaneLayout::split(SplitKind::Right, 2, 0, 2), None, "activa fuera de rango");
    }

    #[test]
    fn collapsing_always_returns_to_single() {
        assert_eq!(PaneLayout::Horizontal { secondary: 1 }.collapse(), PaneLayout::Single);
        assert_eq!(PaneLayout::Vertical { secondary: 0 }.collapse(), PaneLayout::Single);
        assert_eq!(PaneLayout::Single.collapse(), PaneLayout::Single);
        assert_eq!(PaneLayout::Single.secondary(), None);
    }

    #[test]
    fn removing_the_secondary_collapses_the_split() {
        let pane = PaneLayout::Horizontal { secondary: 1 };
        assert_eq!(pane.after_removal(1, Some(0), 1), PaneLayout::Single);
    }

    #[test]
    fn removing_before_the_secondary_shifts_its_index() {
        let pane = PaneLayout::Vertical { secondary: 2 };
        assert_eq!(
            pane.after_removal(0, Some(0), 2),
            PaneLayout::Vertical { secondary: 1 },
            "la pestaña secundaria sigue siendo la misma"
        );
    }

    #[test]
    fn removing_an_unrelated_tab_keeps_the_split() {
        let pane = PaneLayout::Horizontal { secondary: 0 };
        assert_eq!(pane.after_removal(1, Some(2), 2), PaneLayout::Horizontal { secondary: 0 });
    }

    #[test]
    fn a_removal_that_would_duplicate_the_primary_collapses() {
        let pane = PaneLayout::Horizontal { secondary: 1 };
        assert_eq!(
            pane.after_removal(0, Some(1), 1),
            PaneLayout::Single,
            "el primario y el secundario nunca muestran la misma pestaña"
        );
    }

    #[test]
    fn moving_a_tab_reorders_at_bounds() {
        let mut tabs = vec!["a", "b", "c"];
        assert!(move_tab(&mut tabs, 0, 2));
        assert_eq!(tabs, vec!["b", "c", "a"]);
        assert!(move_tab(&mut tabs, 2, 0));
        assert_eq!(tabs, vec!["a", "b", "c"]);
        assert!(!move_tab(&mut tabs, 1, 1), "mover a la misma posición no cambia nada");
        assert!(!move_tab(&mut tabs, 0, 3), "destino fuera de rango");
        assert!(!move_tab(&mut tabs, 3, 0), "origen fuera de rango");
        assert_eq!(tabs, vec!["a", "b", "c"]);
    }

    #[test]
    fn remapping_tracks_the_moved_and_shifted_indices() {
        assert_eq!(remap_index(0, 0, 2), 2, "la pestaña movida sigue su nuevo sitio");
        assert_eq!(remap_index(2, 2, 0), 0);
        assert_eq!(remap_index(1, 0, 2), 0, "las intermedias se desplazan a la izquierda");
        assert_eq!(remap_index(2, 0, 2), 1);
        assert_eq!(remap_index(1, 2, 0), 2, "las intermedias se desplazan a la derecha");
        assert_eq!(remap_index(0, 2, 0), 1);
        assert_eq!(remap_index(1, 1, 1), 1);
    }

    #[test]
    fn reordering_remaps_the_secondary_pane() {
        let pane = PaneLayout::Horizontal { secondary: 2 };
        assert_eq!(
            pane.after_move(0, 2),
            PaneLayout::Horizontal { secondary: 1 },
            "el panel secundario sigue mostrando la misma pestaña"
        );
        assert_eq!(PaneLayout::Single.after_move(0, 2), PaneLayout::Single);
    }

    // --- Grupos jerárquicos (ARK-103) -------------------------------------

    fn host_in_group(id: &str, name: &str, group: Option<&str>) -> HostView {
        HostView { group: group.map(str::to_owned), ..host(id, name) }
    }

    #[test]
    fn group_segments_split_on_slash_and_cap_depth() {
        assert_eq!(group_segments(Some("AWS")), vec!["AWS"]);
        assert_eq!(group_segments(Some(" AWS / producción ")), vec!["AWS", "producción"]);
        assert_eq!(group_segments(Some("A//B/")), vec!["A", "B"]);
        assert!(group_segments(None).is_empty());
        assert!(group_segments(Some("   ")).is_empty());
        assert_eq!(
            group_segments(Some("a/b/c/d")),
            vec!["a", "b", "c"],
            "solo se muestran tres niveles"
        );
    }

    #[test]
    fn group_tree_nests_names_and_counts_the_subtree() {
        let hosts = vec![
            host_in_group("1", "api", Some("AWS/producción")),
            host_in_group("2", "db", Some("AWS/producción")),
            host_in_group("3", "bastión", Some("AWS")),
            host_in_group("4", "web", Some("Oficina")),
        ];
        let tree = group_tree(&hosts);

        assert_eq!(tree.len(), 2, "dos grupos raíz: AWS y Oficina");
        assert_eq!(tree[0].path, vec!["AWS".to_owned()]);
        assert_eq!(tree[0].count, 3, "el padre cuenta a sus hijos");
        assert_eq!(tree[0].hosts.len(), 1, "el host directo del padre");
        assert_eq!(tree[0].children.len(), 1);
        let nested = &tree[0].children[0];
        assert_eq!(nested.path, vec!["AWS".to_owned(), "producción".to_owned()]);
        assert_eq!(nested.depth, 1);
        assert_eq!(nested.count, 2);
        assert_eq!(nested.label(), "producción");
        assert_eq!(tree[1].path, vec!["Oficina".to_owned()]);
        assert_eq!(tree[1].count, 1);
    }

    #[test]
    fn group_tree_puts_sin_grupo_last_and_merges_empty_names() {
        let hosts = vec![
            host_in_group("1", "suelto", None),
            host_in_group("2", "vacío", Some("")),
            host_in_group("3", "blancos", Some("   ")),
            host_in_group("4", "api", Some("AWS")),
        ];
        let tree = group_tree(&hosts);

        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].path, vec!["AWS".to_owned()]);
        assert_eq!(tree[1].path, Vec::<String>::new());
        assert_eq!(tree[1].label(), "Sin grupo");
        assert_eq!(tree[1].count, 3, "None, vacío y solo espacios comparten nodo");
        assert!(group_tree(&[]).is_empty());
    }

    #[test]
    fn group_tree_orders_named_groups_alphabetically_and_keeps_host_order() {
        let mut favorite = host_in_group("1", "Zulu", Some("Red"));
        favorite.favorite = true;
        let hosts = vec![
            host_in_group("2", "beta", Some("Zeta")),
            host_in_group("3", "alfa", Some("alfa")),
            favorite,
            host_in_group("4", "alba", Some("Red")),
        ];
        let tree = group_tree(&hosts);

        let names: Vec<&str> = tree.iter().map(GroupNode::label).collect();
        assert_eq!(
            names,
            vec!["alfa", "Red", "Zeta"],
            "orden alfabético sin distinguir mayúsculas"
        );
        let red = &tree[1].hosts;
        assert_eq!(red[0].name, "Zulu", "el orden recibido se conserva en cada grupo");
        assert_eq!(red[1].name, "alba");
    }

    #[test]
    fn group_filter_matches_the_selected_branch() {
        assert!(GroupFilter::All.matches(Some("AWS/producción")));

        assert!(GroupFilter::Path("AWS".into()).matches(Some("AWS")));
        assert!(GroupFilter::Path("AWS".into()).matches(Some("AWS/producción")));
        assert!(!GroupFilter::Path("AWS".into()).matches(Some("AWSX")));
        assert!(!GroupFilter::Path("AWS".into()).matches(None));

        assert!(GroupFilter::Ungrouped.matches(None));
        assert!(GroupFilter::Ungrouped.matches(Some("  ")));
        assert!(!GroupFilter::Ungrouped.matches(Some("AWS")));
    }

    #[test]
    fn group_filter_choices_list_every_level_and_sin_grupo() {
        let hosts = vec![
            host_in_group("1", "api", Some("AWS/producción")),
            host_in_group("2", "suelto", None),
        ];
        let choices = group_filter_choices(&hosts);

        assert_eq!(
            choices,
            vec![
                GroupFilter::All,
                GroupFilter::Path("AWS".into()),
                GroupFilter::Path("AWS/producción".into()),
                GroupFilter::Ungrouped,
            ]
        );
        assert_eq!(GroupFilter::All.label(), "Todos los grupos");
        assert_eq!(GroupFilter::Ungrouped.label(), "Sin grupo");
    }

    #[test]
    fn a_single_ungrouped_node_is_rendered_flat() {
        assert!(should_flatten(&group_tree(&[host_in_group("1", "suelto", None)])));
        assert!(!should_flatten(&group_tree(&[host_in_group("1", "api", Some("AWS"))])));
        assert!(!should_flatten(&[]));
    }

    // --- Búsqueda difusa (ARK-114) ----------------------------------------

    #[test]
    fn fuzzy_score_ranks_exact_then_prefix_then_substring() {
        let exact = fuzzy_score("prod", "prod").expect("coincidencia exacta");
        let prefix = fuzzy_score("prod", "producción").expect("prefijo");
        let substring = fuzzy_score("prod", "servidor-prod").expect("subcadena");
        assert!(exact > prefix, "{exact} > {prefix}");
        assert!(prefix > substring, "{prefix} > {substring}");
    }

    #[test]
    fn fuzzy_score_accepts_subsequences_and_is_case_insensitive() {
        assert!(fuzzy_score("pdc", "producción").is_some(), "subsecuencia con huecos");
        assert_eq!(
            fuzzy_score("PROD", "Producción"),
            fuzzy_score("prod", "producción"),
            "no distingue mayúsculas"
        );
        assert!(fuzzy_score("xyz", "producción").is_none());
        assert!(fuzzy_score("producción", "prod").is_none(), "la consulta no cabe");
        assert_eq!(fuzzy_score("", "lo que sea"), Some(0), "sin consulta todo coincide");
    }

    #[test]
    fn fuzzy_score_penalizes_gaps() {
        let tight = fuzzy_score("ab", "abxxxx").expect("subcadena al inicio");
        let gappy = fuzzy_score("ab", "a------b").expect("subsecuencia con huecos");
        assert!(tight > gappy, "{tight} > {gappy}");
    }

    fn tagged(mut host: HostView, tags: &[&str]) -> HostView {
        host.tags = tags.iter().map(|tag| (*tag).to_owned()).collect();
        host
    }

    #[test]
    fn rank_hosts_orders_by_score_then_favorite_then_name() {
        let hosts = vec![
            host_in_group("1", "web-prod", None),
            host_in_group("2", "prod", None),
            host_in_group("3", "Producción", None),
        ];
        let ranked = rank_hosts("prod", &hosts);
        let names: Vec<&str> = ranked.iter().map(|entry| entry.host.name.as_str()).collect();
        assert_eq!(names, vec!["prod", "Producción", "web-prod"]);

        let mut favorite = host_in_group("4", "zeta", None);
        favorite.favorite = true;
        let ranked = rank_hosts("", &[host_in_group("5", "alfa", None), favorite]);
        assert_eq!(ranked[0].host.name, "zeta", "sin consulta mandan los favoritos");
        assert!(ranked[0].reason.is_none());
        assert_eq!(ranked.len(), 2, "sin consulta se listan todos");
    }

    #[test]
    fn rank_hosts_matches_hostname_and_tags_and_explains_the_reason() {
        let mut by_name = host_in_group("1", "API", None);
        by_name.hostname = "api.internal.example".into();
        let by_tag = tagged(host_in_group("2", "db", None), &["producción", "postgres"]);
        let hosts = vec![by_name, by_tag];

        let ranked = rank_hosts("internal", &hosts);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].host.name, "API");
        assert_eq!(ranked[0].reason.as_deref(), Some("hostname"));

        let ranked = rank_hosts("prod", &hosts);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].host.name, "db");
        assert_eq!(ranked[0].reason.as_deref(), Some("tag «producción»"));
    }

    #[test]
    fn rank_hosts_keeps_the_old_substring_fallback() {
        let hosts = vec![tagged(host_in_group("1", "casa", None), &["oficina"])];
        assert_eq!(rank_hosts("ofic", &hosts).len(), 1, "las tags siguen filtrando");
        assert_eq!(rank_hosts("casa", &hosts).len(), 1, "el nombre sigue filtrando");
        assert!(rank_hosts("nada-que-ver", &hosts).is_empty());
    }

    // --- Selección masiva (ARK-107) ---------------------------------------

    #[test]
    fn toggling_a_selection_returns_its_new_state() {
        let mut selected = BTreeSet::new();
        assert!(toggle_selection(&mut selected, "a"));
        assert!(selected.contains("a"));
        assert!(!toggle_selection(&mut selected, "a"));
        assert!(selected.is_empty());
    }

    #[test]
    fn pruning_drops_hosts_that_no_longer_exist() {
        let hosts = vec![host_in_group("a", "uno", None)];
        let mut selected: BTreeSet<String> = ["a", "b"].iter().map(|id| (*id).to_owned()).collect();
        prune_selection(&mut selected, &hosts);
        assert_eq!(selected, BTreeSet::from(["a".to_owned()]));
    }

    #[test]
    fn hosts_label_pluralizes_in_spanish() {
        assert_eq!(hosts_label(1), "1 host");
        assert_eq!(hosts_label(0), "0 hosts");
        assert_eq!(hosts_label(3), "3 hosts");
    }

    #[test]
    fn metrics_summary_formats_compact_badges() {
        let metrics = ServerMetrics::new(42.4, 512, 1024, None, None, 12.0, chrono::Utc::now())
            .expect("métricas válidas");
        let summary = HostMetricsSummary::from_metrics(&metrics);

        assert_eq!(summary.cpu_label(), "CPU 42%");
        assert_eq!(summary.ram_label(), "RAM 50%");
        let tooltip = summary.tooltip();
        assert!(tooltip.contains("CPU 42%"), "tooltip inesperado: {tooltip}");
        assert!(tooltip.contains("RAM 50%"), "tooltip inesperado: {tooltip}");
    }

    #[test]
    fn metrics_interval_label_shows_the_configured_seconds() {
        assert_eq!(metrics_interval_label(2), "Sondeo cada 2 s");
        assert_eq!(metrics_interval_label(10), "Sondeo cada 10 s");
    }

    #[test]
    fn update_for_group_keeps_the_endpoint_and_changes_only_the_group() {
        let mut host_view = host_in_group("nope", "api", None);
        assert!(update_for_group(&host_view, Some("AWS")).is_err(), "id inválido");

        let host_id = HostId::new();
        host_view.id = host_id.to_string();
        host_view.tags = vec!["prod".into()];
        let bastion = HostId::new();
        host_view.jump_host_id = Some(bastion.to_string());
        let command = update_for_group(&host_view, Some("AWS/producción")).expect("comando");
        assert_eq!(command.id, host_id);
        assert_eq!(command.name, "api");
        assert_eq!(command.hostname, "example.com");
        assert_eq!(command.group.as_deref(), Some("AWS/producción"));
        assert_eq!(command.tags, vec!["prod".to_owned()]);
        assert_eq!(command.jump_host_id, Some(bastion), "el bastión debe conservarse");
        assert!(matches!(command.auth, AuthMethod::Agent));
        assert!(command.password.is_none(), "no se toca el secreto guardado");

        let command = update_for_group(&host_view, None).expect("quitar grupo");
        assert!(command.group.is_none());
    }

    #[test]
    fn update_for_group_preserves_key_and_password_auth() {
        let mut host_view = host("", "api");
        host_view.id = HostId::new().to_string();
        host_view.auth_kind = "private_key".into();
        host_view.key_path = Some("~/.ssh/id_ed25519".into());
        let command = update_for_group(&host_view, None).expect("comando");
        assert_eq!(command.auth, AuthMethod::PrivateKey { path: "~/.ssh/id_ed25519".into() });

        host_view.auth_kind = "password".into();
        let command = update_for_group(&host_view, None).expect("comando");
        assert_eq!(command.auth, AuthMethod::Password);

        host_view.key_path = None;
        host_view.auth_kind = "private_key".into();
        assert!(update_for_group(&host_view, None).is_err(), "clave sin ruta");
    }

    #[test]
    fn onboarding_reset_reopens_without_deleting_the_profile() {
        let mut reset = OnboardingReset::default();
        assert!(!reset.take());
        reset.request();
        assert!(reset.take());
        assert!(!reset.take());

        let profile = ProfileView {
            id: "p".into(),
            name: "Ana".into(),
            email: Some("ana@example.com".into()),
            accent_hex: "#2dd4bf".into(),
            avatar_url: None,
            avatar_file: None,
            use_gravatar: true,
            avatar_local: None,
            avatar_cache: None,
            initials: "A".into(),
            is_gravatar: false,
        };
        let draft = OnboardingReset::reopen(&profile);
        assert_eq!(draft.name, "Ana");
        assert!(!draft.editing);
        assert_eq!(draft.step, 0);
    }

    #[test]
    fn local_forward_form_builds_a_loopback_rule() {
        let rule = parse_forward_form(false, "8080", "db.internal", "5432").expect("regla válida");
        assert_eq!(
            rule,
            ForwardRule::Local {
                bind: "127.0.0.1".to_owned(),
                bind_port: 8080,
                target_host: "db.internal".to_owned(),
                target_port: 5432,
            }
        );
    }

    #[test]
    fn local_forward_form_trims_whitespace() {
        let rule =
            parse_forward_form(false, " 8080 ", " db.internal ", " 5432 ").expect("regla válida");
        assert_eq!(rule.bind_port(), 8080);
        assert_eq!(rule.target_host(), "db.internal");
        assert_eq!(rule.target_port(), 5432);
    }

    #[test]
    fn local_forward_form_rejects_port_zero() {
        assert!(parse_forward_form(false, "0", "db.internal", "5432").is_err(), "puerto local 0");
        assert!(parse_forward_form(false, "8080", "db.internal", "0").is_err(), "puerto destino 0");
    }

    #[test]
    fn local_forward_form_rejects_non_numeric_ports() {
        assert!(
            parse_forward_form(false, "http", "db.internal", "5432").is_err(),
            "local no numérico"
        );
        let remote = parse_forward_form(true, "9000", "127.0.0.1", "3000").expect("remoto válido");
        assert!(matches!(remote, ForwardRule::Remote { .. }));
        assert!(
            parse_forward_form(false, "8080", "db.internal", "db").is_err(),
            "destino no numérico"
        );
    }

    #[test]
    fn local_forward_form_rejects_out_of_range_ports() {
        assert!(parse_forward_form(false, "65536", "db.internal", "5432").is_err(), "local fuera");
        assert!(
            parse_forward_form(false, "8080", "db.internal", "70000").is_err(),
            "destino fuera"
        );
    }

    #[test]
    fn local_forward_form_rejects_an_empty_target_host() {
        assert!(parse_forward_form(false, "8080", "   ", "5432").is_err(), "host vacío");
    }

    #[test]
    fn remote_forward_errors_are_reported_as_unsupported() {
        let message = forward_error_text(
            "regla de reenvío inválida: reenvío no soportado: reenvío remoto (-R)",
        );
        assert_eq!(message, REMOTE_FORWARD_UNSUPPORTED);
        assert!(message.contains("no está soportado"));
    }

    #[test]
    fn dashboard_orders_by_cpu_and_puts_missing_samples_last() {
        let hosts = vec![host("a", "Alpha"), host("b", "Beta"), host("c", "Gamma")];
        let mut metrics = HashMap::new();
        metrics
            .insert("a".to_owned(), HostMetricsSummary { cpu_percent: 10.0, memory_percent: 20.0 });
        metrics
            .insert("b".to_owned(), HostMetricsSummary { cpu_percent: 80.0, memory_percent: 30.0 });
        let rows = dashboard_rows(&hosts, &metrics);
        assert_eq!(rows[0].0.name, "Beta");
        assert_eq!(rows[1].0.name, "Alpha");
        assert!(rows[2].1.is_none(), "sin datos al final");
    }

    #[test]
    fn broadcast_payload_rejects_blank_commands() {
        assert_eq!(broadcast_payload(""), None);
        assert_eq!(broadcast_payload("   \r\n"), None);
    }

    #[test]
    fn broadcast_payload_adds_exactly_one_trailing_carriage_return() {
        assert_eq!(broadcast_payload("ls -la").as_deref(), Some("ls -la\r"));
        assert_eq!(broadcast_payload("ls -la\r\n\n").as_deref(), Some("ls -la\r"));
        assert_eq!(broadcast_payload("  uptime  ").as_deref(), Some("uptime\r"));
    }

    #[test]
    fn broadcast_targets_include_only_connected_tabs_and_warn_on_the_rest() {
        let mut connected = tab(None, None);
        connected.title = "local".into();
        connected.status = TabStatus::Connected;
        let mut reconnecting = tab(None, None);
        reconnecting.title = "remota".into();
        reconnecting.status = TabStatus::Reconnecting;
        let mut closed = tab(None, None);
        closed.title = "vieja".into();
        closed.status = TabStatus::Closed;
        let tabs = vec![connected, reconnecting, closed];
        let selected = BTreeSet::from([0, 1, 2, 9]);
        let (targets, warnings) = broadcast_targets(&tabs, &selected);
        assert_eq!(targets, vec![0]);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("remota"));
        assert!(warnings[0].contains("reconectando"));
        assert!(warnings[1].contains("vieja"));
        assert!(warnings[1].contains("cerrada"));
    }

    #[test]
    fn attachment_insertion_leaves_plain_paths_unquoted() {
        assert_eq!(attachment_insertion(&[PathBuf::from("/tmp/a.txt")]), "/tmp/a.txt");
    }

    #[test]
    fn attachment_insertion_quotes_paths_with_spaces_and_quotes() {
        assert_eq!(
            attachment_insertion(&[PathBuf::from("/tmp/my file.txt")]),
            "'/tmp/my file.txt'"
        );
        assert_eq!(attachment_insertion(&[PathBuf::from("/tmp/it's.txt")]), "'/tmp/it'\\''s.txt'");
    }

    #[test]
    fn attachment_insertion_rejects_empty_nul_and_control_paths() {
        assert_eq!(attachment_insertion(&[]), "");
        assert_eq!(attachment_insertion(&[PathBuf::from("")]), "");
        assert_eq!(attachment_insertion(&[PathBuf::from("line\nbreak")]), "");
        #[cfg(unix)]
        {
            use std::{ffi::OsString, os::unix::ffi::OsStringExt};
            let nul = PathBuf::from(OsString::from_vec(b"nul\0byte".to_vec()));
            assert_eq!(attachment_insertion(&[nul]), "");
        }
    }

    #[cfg(unix)]
    #[test]
    fn attachment_insertion_rejects_non_utf8_paths() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let invalid = PathBuf::from(OsString::from_vec(vec![0xff, 0xfe]));
        assert_eq!(attachment_insertion(&[invalid]), "");
    }

    #[test]
    fn attachment_insertion_caps_count_and_path_length() {
        let paths: Vec<PathBuf> =
            (0..MAX_ATTACHMENTS + 5).map(|index| PathBuf::from(format!("/tmp/{index}"))).collect();
        assert_eq!(attachment_insertion(&paths).split(' ').count(), MAX_ATTACHMENTS);
        let long = PathBuf::from("a".repeat(MAX_ATTACHMENT_PATH_LEN + 1));
        assert_eq!(attachment_insertion(&[long]), "");
    }

    fn avatar_profile(id: &str) -> ProfileView {
        ProfileView {
            id: id.into(),
            name: "Ana".into(),
            email: Some("ana@example.com".into()),
            accent_hex: "#2dd4bf".into(),
            avatar_url: Some("https://www.gravatar.com/avatar/abc?d=identicon&s=200".into()),
            avatar_file: None,
            avatar_local: None,
            avatar_cache: None,
            use_gravatar: true,
            initials: "A".into(),
            is_gravatar: true,
        }
    }

    #[test]
    fn gravatar_cache_path_names_files_by_profile_id() {
        assert_eq!(
            gravatar_cache_path(Path::new("/data"), "1111"),
            PathBuf::from("/data/avatars/gravatar-1111.img")
        );
    }

    #[test]
    fn avatar_size_allowed_caps_payloads_at_two_mib() {
        assert!(avatar_size_allowed(0));
        assert!(avatar_size_allowed(MAX_AVATAR_BYTES));
        assert!(!avatar_size_allowed(MAX_AVATAR_BYTES + 1));
    }

    #[test]
    fn content_length_allowed_rejects_oversized_declarations() {
        assert!(content_length_allowed(None));
        assert!(content_length_allowed(Some(" 1024 ")));
        assert!(!content_length_allowed(Some("999999999")));
        assert!(!content_length_allowed(Some("no-es-un-numero")));
    }

    #[test]
    fn gravatar_request_skips_disabled_local_cached_and_attempted_profiles() {
        let disabled = ProfileView { use_gravatar: false, ..avatar_profile("p1") };
        assert_eq!(gravatar_request(&disabled, &BTreeSet::new(), false), None);

        let local = ProfileView { avatar_local: Some("/tmp/a.png".into()), ..avatar_profile("p2") };
        assert_eq!(gravatar_request(&local, &BTreeSet::new(), false), None);

        let cached = avatar_profile("p3");
        assert_eq!(gravatar_request(&cached, &BTreeSet::new(), true), None);

        let attempted = avatar_profile("p4");
        let tried = BTreeSet::from(["p4".to_owned()]);
        assert_eq!(gravatar_request(&attempted, &tried, false), None);
    }

    #[test]
    fn gravatar_request_fetches_an_enabled_https_avatar() {
        let profile = avatar_profile("p5");
        let request = gravatar_request(&profile, &BTreeSet::new(), false).expect("debe descargar");
        assert_eq!(request.profile_id, "p5");
        assert!(request.url.starts_with("https://"));

        let file_url =
            ProfileView { avatar_url: Some("file:///tmp/a.png".into()), ..avatar_profile("p6") };
        assert_eq!(gravatar_request(&file_url, &BTreeSet::new(), false), None);
    }

    #[test]
    fn center_crop_handles_wide_tall_and_square_images() {
        assert_eq!(center_crop(90, 40), (25, 0, 40));
        assert_eq!(center_crop(40, 90), (0, 25, 40));
        assert_eq!(center_crop(64, 64), (0, 0, 64));
        assert_eq!(center_crop(0, 10), (0, 5, 0));
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([20, 40, 60, 255]));
        let mut bytes = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("png válido");
        bytes
    }

    #[test]
    fn cropped_avatar_returns_a_square_png() {
        for (width, height) in [(90, 40), (40, 90), (64, 64)] {
            let cropped = cropped_avatar(&png_bytes(width, height)).expect("recorte válido");
            let decoded = image::load_from_memory(&cropped).expect("png de salida");
            assert_eq!((decoded.width(), decoded.height()), (CROP_SIDE, CROP_SIDE));
        }
    }

    #[test]
    fn cropped_avatar_rejects_invalid_bytes() {
        let error = cropped_avatar(b"no es una imagen").unwrap_err();
        assert!(error.contains("decodificar"), "mensaje inesperado: {error}");
    }

    #[test]
    fn cropped_avatar_rejects_oversized_inputs() {
        let oversized = vec![0u8; MAX_AVATAR_BYTES as usize + 1];
        let error = cropped_avatar(&oversized).unwrap_err();
        assert!(error.contains("2 MiB"), "mensaje inesperado: {error}");
    }

    #[test]
    fn voice_command_splits_program_and_arguments() {
        assert_eq!(
            voice_words("whisper --model /tmp/m.bin"),
            Some(("whisper".to_owned(), vec!["--model".to_owned(), "/tmp/m.bin".to_owned()]))
        );
        assert_eq!(voice_words("   "), None);
    }
}
