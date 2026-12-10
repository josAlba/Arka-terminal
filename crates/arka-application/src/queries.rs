use std::sync::Arc;

use arka_domain::{HostId, SessionId};

use crate::{
    error::ApplicationError,
    ports::{
        HostRepository, KnownHostKeyView, KnownHostsInspector, ProfileRepository, SecretStore,
        SessionRepository, SnippetRepository,
    },
    views::{HostView, ProfileView, SessionView, SnippetView},
};

use super::cqrs::{Query, QueryHandler};

/// Lists every saved host, newest name order preserved by the adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListHosts;

impl Query for ListHosts {
    type Output = Vec<HostView>;
}

pub struct ListHostsHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
}

impl ListHostsHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, secrets: Arc<dyn SecretStore>) -> Self {
        Self { hosts, secrets }
    }
}

impl QueryHandler<ListHosts> for ListHostsHandler {
    fn handle(&self, _query: ListHosts) -> Result<Vec<HostView>, ApplicationError> {
        let hosts = self.hosts.list()?;
        let mut views = Vec::with_capacity(hosts.len());
        for host in hosts {
            let has_password = self.secrets.get_password(host.id())?.is_some();
            views.push(HostView::from_host(&host, has_password));
        }
        Ok(views)
    }
}

/// Returns a single host.
#[derive(Debug, Clone, Copy)]
pub struct GetHost {
    pub id: HostId,
}

impl Query for GetHost {
    type Output = Option<HostView>;
}

pub struct GetHostHandler {
    hosts: Arc<dyn HostRepository>,
    secrets: Arc<dyn SecretStore>,
}

impl GetHostHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, secrets: Arc<dyn SecretStore>) -> Self {
        Self { hosts, secrets }
    }
}

impl QueryHandler<GetHost> for GetHostHandler {
    fn handle(&self, query: GetHost) -> Result<Option<HostView>, ApplicationError> {
        let Some(host) = self.hosts.find_by_id(query.id)? else {
            return Ok(None);
        };
        let has_password = self.secrets.get_password(query.id)?.is_some();
        Ok(Some(HostView::from_host(&host, has_password)))
    }
}

/// Returns the onboarding profile, or `None` on first run.
#[derive(Debug, Clone, Copy, Default)]
pub struct GetProfile;

impl Query for GetProfile {
    type Output = Option<ProfileView>;
}

pub struct GetProfileHandler {
    profiles: Arc<dyn ProfileRepository>,
}

impl GetProfileHandler {
    pub fn new(profiles: Arc<dyn ProfileRepository>) -> Self {
        Self { profiles }
    }
}

impl QueryHandler<GetProfile> for GetProfileHandler {
    fn handle(&self, _query: GetProfile) -> Result<Option<ProfileView>, ApplicationError> {
        Ok(self.profiles.find()?.as_ref().map(ProfileView::from_profile))
    }
}

/// Lists every saved profile (ARK-405). The active one is not marked here: the
/// UI compares ids against the selection it persisted in `ui-settings.conf`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListProfiles;

impl Query for ListProfiles {
    type Output = Vec<ProfileView>;
}

pub struct ListProfilesHandler {
    profiles: Arc<dyn ProfileRepository>,
}

impl ListProfilesHandler {
    pub fn new(profiles: Arc<dyn ProfileRepository>) -> Self {
        Self { profiles }
    }
}

impl QueryHandler<ListProfiles> for ListProfilesHandler {
    fn handle(&self, _query: ListProfiles) -> Result<Vec<ProfileView>, ApplicationError> {
        Ok(self.profiles.list()?.iter().map(ProfileView::from_profile).collect())
    }
}

/// Lists every known session (live or persisted).
#[derive(Debug, Clone, Copy, Default)]
pub struct ListSessions;

impl Query for ListSessions {
    type Output = Vec<SessionView>;
}

pub struct ListSessionsHandler {
    sessions: Arc<dyn SessionRepository>,
}

impl ListSessionsHandler {
    pub fn new(sessions: Arc<dyn SessionRepository>) -> Self {
        Self { sessions }
    }
}

impl QueryHandler<ListSessions> for ListSessionsHandler {
    fn handle(&self, _query: ListSessions) -> Result<Vec<SessionView>, ApplicationError> {
        Ok(self.sessions.list()?.iter().map(SessionView::from_session).collect())
    }
}

/// Returns a single session.
#[derive(Debug, Clone, Copy)]
pub struct GetSession {
    pub id: SessionId,
}

impl Query for GetSession {
    type Output = Option<SessionView>;
}

pub struct GetSessionHandler {
    sessions: Arc<dyn SessionRepository>,
}

impl GetSessionHandler {
    pub fn new(sessions: Arc<dyn SessionRepository>) -> Self {
        Self { sessions }
    }
}

impl QueryHandler<GetSession> for GetSessionHandler {
    fn handle(&self, query: GetSession) -> Result<Option<SessionView>, ApplicationError> {
        Ok(self.sessions.find(query.id)?.as_ref().map(SessionView::from_session))
    }
}

/// Lists every saved command snippet, sorted by name by the adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListSnippets;

impl Query for ListSnippets {
    type Output = Vec<SnippetView>;
}

pub struct ListSnippetsHandler {
    snippets: Arc<dyn SnippetRepository>,
}

impl ListSnippetsHandler {
    pub fn new(snippets: Arc<dyn SnippetRepository>) -> Self {
        Self { snippets }
    }
}

impl QueryHandler<ListSnippets> for ListSnippetsHandler {
    fn handle(&self, _query: ListSnippets) -> Result<Vec<SnippetView>, ApplicationError> {
        Ok(self.snippets.list()?.iter().map(SnippetView::from_snippet).collect())
    }
}

/// Returns the host keys recorded in `~/.ssh/known_hosts` for a saved host.
#[derive(Debug, Clone, Copy)]
pub struct GetKnownHostKeys {
    pub host_id: HostId,
}

impl Query for GetKnownHostKeys {
    type Output = Vec<KnownHostKeyView>;
}

pub struct GetKnownHostKeysHandler {
    hosts: Arc<dyn HostRepository>,
    known_hosts: Arc<dyn KnownHostsInspector>,
}

impl GetKnownHostKeysHandler {
    pub fn new(hosts: Arc<dyn HostRepository>, known_hosts: Arc<dyn KnownHostsInspector>) -> Self {
        Self { hosts, known_hosts }
    }
}

impl QueryHandler<GetKnownHostKeys> for GetKnownHostKeysHandler {
    fn handle(&self, query: GetKnownHostKeys) -> Result<Vec<KnownHostKeyView>, ApplicationError> {
        let host = self
            .hosts
            .find_by_id(query.host_id)?
            .ok_or(ApplicationError::HostNotFound(query.host_id))?;
        self.known_hosts
            .inspect(&host)
            .map_err(|error| ApplicationError::InvalidInput(error.to_string()))
    }
}
