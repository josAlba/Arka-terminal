use std::path::Path;

use serde::{Deserialize, Serialize};

/// Git facts detected for a working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitContext {
    root: String,
    branch: String,
    head: Option<String>,
    dirty: bool,
    ahead: usize,
    behind: usize,
    upstream: Option<String>,
}

impl GitContext {
    /// Builds a context whose upstream is unknown.
    ///
    /// Inspectors that know the tracking branch call [`GitContext::with_upstream`]
    /// so the difference between "no upstream" and "in sync" stays visible.
    #[must_use]
    pub fn new(
        root: impl Into<String>,
        branch: impl Into<String>,
        head: Option<String>,
        dirty: bool,
        ahead: usize,
        behind: usize,
    ) -> Self {
        Self {
            root: root.into(),
            branch: branch.into(),
            head,
            dirty,
            ahead,
            behind,
            upstream: None,
        }
    }

    /// Records the tracking branch (`origin/main`, …).
    ///
    /// Without an upstream there is nothing to compare against, so any
    /// divergence counters are dropped instead of reporting a fake `↑0 ↓0`.
    #[must_use]
    pub fn with_upstream(mut self, upstream: Option<String>) -> Self {
        self.upstream = upstream.filter(|value| !value.trim().is_empty());
        if self.upstream.is_none() {
            self.ahead = 0;
            self.behind = 0;
        }
        self
    }

    #[must_use]
    pub fn root(&self) -> &str {
        &self.root
    }

    #[must_use]
    pub fn branch(&self) -> &str {
        &self.branch
    }

    #[must_use]
    pub fn head(&self) -> Option<&str> {
        self.head.as_deref()
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[must_use]
    pub const fn ahead(&self) -> usize {
        self.ahead
    }

    #[must_use]
    pub const fn behind(&self) -> usize {
        self.behind
    }

    /// Tracking branch, e.g. `origin/main`, or `None` when the branch does not
    /// track anything.
    #[must_use]
    pub fn upstream(&self) -> Option<&str> {
        self.upstream.as_deref()
    }

    #[must_use]
    pub const fn has_upstream(&self) -> bool {
        self.upstream.is_some()
    }

    /// Short one-line summary, e.g. `main* ↑2 ↓1` or `main sin upstream`.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut summary = self.branch.clone();
        if self.dirty {
            summary.push('*');
        }
        if self.ahead > 0 {
            summary.push_str(&format!(" ↑{}", self.ahead));
        }
        if self.behind > 0 {
            summary.push_str(&format!(" ↓{}", self.behind));
        }
        // Counters without an upstream cannot happen through the inspectors;
        // only legacy contexts built with `new` may carry them, and repeating
        // "sin upstream" next to real numbers would be confusing.
        if self.upstream.is_none() && self.ahead == 0 && self.behind == 0 {
            summary.push_str(" sin upstream");
        }
        summary
    }
}

/// Snapshot of the directory context for a terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceContext {
    path: String,
    git: Option<GitContext>,
}

impl WorkspaceContext {
    #[must_use]
    pub fn new(path: impl Into<String>, git: Option<GitContext>) -> Self {
        Self { path: path.into(), git }
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub const fn git(&self) -> Option<&GitContext> {
        self.git.as_ref()
    }

    #[must_use]
    pub fn name(&self) -> &str {
        Path::new(&self.path).file_name().and_then(|name| name.to_str()).unwrap_or(&self.path)
    }

    #[must_use]
    pub fn is_repo(&self) -> bool {
        self.git.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_includes_dirty_and_sync_state() {
        let git = GitContext::new(
            "/home/me/Arka-ssh",
            "feat/chat-ui",
            Some("abc1234".into()),
            true,
            2,
            1,
        )
        .with_upstream(Some("origin/feat/chat-ui".into()));
        assert_eq!(git.summary(), "feat/chat-ui* ↑2 ↓1");
        assert!(git.is_dirty());
        assert_eq!(git.ahead(), 2);
        assert_eq!(git.behind(), 1);
        assert_eq!(git.upstream(), Some("origin/feat/chat-ui"));
        assert!(git.has_upstream());
    }

    #[test]
    fn clean_branch_without_upstream_is_not_reported_as_synced() {
        let git = GitContext::new("/repo", "main", None, false, 0, 0);
        assert_eq!(git.summary(), "main sin upstream");
        assert_eq!(git.upstream(), None);
        assert!(!git.has_upstream());
    }

    #[test]
    fn clean_branch_with_an_upstream_is_up_to_date() {
        let git = GitContext::new("/repo", "main", None, false, 0, 0)
            .with_upstream(Some("origin/main".into()));
        assert_eq!(git.summary(), "main");
    }

    #[test]
    fn an_absent_upstream_drops_divergence_counters() {
        let git = GitContext::new("/repo", "main", None, false, 3, 2).with_upstream(None);
        assert_eq!((git.ahead(), git.behind()), (0, 0));
        assert_eq!(git.summary(), "main sin upstream");
    }

    #[test]
    fn a_blank_upstream_is_treated_as_missing() {
        let git =
            GitContext::new("/repo", "main", None, false, 1, 1).with_upstream(Some("  ".into()));
        assert_eq!(git.upstream(), None);
        assert!(!git.has_upstream());
        assert_eq!((git.ahead(), git.behind()), (0, 0));
    }

    #[test]
    fn workspace_name_uses_last_path_segment() {
        let workspace = WorkspaceContext::new("/home/me/projects/arka", None);
        assert_eq!(workspace.name(), "arka");
        assert!(!workspace.is_repo());
    }
}
