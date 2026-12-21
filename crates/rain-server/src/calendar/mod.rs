//! Pluggable calendar provider trait, mock/unavailable providers, and sync manager.

#[cfg(target_os = "macos")]
pub mod eventkit;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rain_core::{
    CalendarEvent, CalendarPermission, CalendarProviderKind, CalendarSource, CalendarSyncStatus,
    Vault, VaultEvent,
};
use tokio::sync::{Mutex, broadcast};

/// Boxed `Send` future alias used by [`CalendarProvider`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Snapshot returned by a [`CalendarProvider::fetch`] call.
#[derive(Clone, Debug, Default)]
pub struct CalendarFetchResult {
    /// Current authorization state observed during fetch.
    pub permission: CalendarPermission,
    /// Available calendars (e.g. iCloud, Gmail).
    pub calendars: Vec<CalendarSource>,
    /// Expanded event occurrences for the requested range.
    pub events: Vec<CalendarEvent>,
}

/// Provider-agnostic calendar integration contract.
pub trait CalendarProvider: Send + Sync {
    /// Provider identifier.
    fn kind(&self) -> CalendarProviderKind;

    /// Returns the current authorization state without prompting the user.
    fn permission_status(&self) -> BoxFuture<'_, CalendarPermission>;

    /// Requests calendar read permission (may display an OS dialog).
    fn request_access(&self) -> BoxFuture<'_, Result<CalendarPermission, String>>;

    /// Fetches calendars and expanded event occurrences intersecting `[from, to]`.
    fn fetch(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> BoxFuture<'_, Result<CalendarFetchResult, String>>;
}

/// Returns the default platform [`CalendarProvider`].
#[must_use]
pub fn default_provider(enable_calendar: bool) -> Arc<dyn CalendarProvider> {
    if !enable_calendar {
        return Arc::new(UnavailableCalendarProvider);
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(eventkit::EventKitProvider::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(UnavailableCalendarProvider)
    }
}

/// Fallback provider used when calendar sync is disabled or unsupported on this platform.
pub struct UnavailableCalendarProvider;

impl CalendarProvider for UnavailableCalendarProvider {
    fn kind(&self) -> CalendarProviderKind {
        CalendarProviderKind::AppleEventKit
    }

    fn permission_status(&self) -> BoxFuture<'_, CalendarPermission> {
        Box::pin(async { CalendarPermission::Unavailable })
    }

    fn request_access(&self) -> BoxFuture<'_, Result<CalendarPermission, String>> {
        Box::pin(async { Ok(CalendarPermission::Unavailable) })
    }

    fn fetch(
        &self,
        _from: DateTime<Utc>,
        _to: DateTime<Utc>,
    ) -> BoxFuture<'_, Result<CalendarFetchResult, String>> {
        Box::pin(async {
            Ok(CalendarFetchResult {
                permission: CalendarPermission::Unavailable,
                calendars: Vec::new(),
                events: Vec::new(),
            })
        })
    }
}

/// Mutable state backing [`MockCalendarProvider`] for deterministic tests.
#[derive(Clone, Debug)]
pub struct MockCalendarState {
    pub permission: CalendarPermission,
    pub calendars: Vec<CalendarSource>,
    pub events: Vec<CalendarEvent>,
}

/// In-memory [`CalendarProvider`] used by automated tests (zero macOS TCC dialogs).
pub struct MockCalendarProvider {
    state: StdMutex<MockCalendarState>,
}

impl MockCalendarProvider {
    /// Creates a new mock provider with the given initial permission, calendars, and events.
    #[must_use]
    pub fn new(
        permission: CalendarPermission,
        calendars: Vec<CalendarSource>,
        events: Vec<CalendarEvent>,
    ) -> Self {
        Self {
            state: StdMutex::new(MockCalendarState {
                permission,
                calendars,
                events,
            }),
        }
    }

    /// Updates the mock permission state.
    pub fn set_permission(&self, permission: CalendarPermission) {
        self.state.lock().expect("mock lock").permission = permission;
    }

    /// Replaces mock calendars and events.
    pub fn set_data(&self, calendars: Vec<CalendarSource>, events: Vec<CalendarEvent>) {
        let mut st = self.state.lock().expect("mock lock");
        st.calendars = calendars;
        st.events = events;
    }
}

impl CalendarProvider for MockCalendarProvider {
    fn kind(&self) -> CalendarProviderKind {
        CalendarProviderKind::AppleEventKit
    }

    fn permission_status(&self) -> BoxFuture<'_, CalendarPermission> {
        let perm = self.state.lock().expect("mock lock").permission;
        Box::pin(async move { perm })
    }

    fn request_access(&self) -> BoxFuture<'_, Result<CalendarPermission, String>> {
        let mut st = self.state.lock().expect("mock lock");
        if st.permission == CalendarPermission::NotDetermined {
            st.permission = CalendarPermission::Authorized;
        }
        let perm = st.permission;
        Box::pin(async move { Ok(perm) })
    }

    fn fetch(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> BoxFuture<'_, Result<CalendarFetchResult, String>> {
        let st = self.state.lock().expect("mock lock").clone();
        let from_s = from.to_rfc3339();
        let to_s = to.to_rfc3339();
        let events = if st.permission == CalendarPermission::Authorized {
            st.events
                .into_iter()
                .filter(|ev| ev.end_at >= from_s && ev.start_at <= to_s)
                .collect()
        } else {
            Vec::new()
        };
        let calendars = if st.permission == CalendarPermission::Authorized {
            st.calendars
        } else {
            Vec::new()
        };
        Box::pin(async move {
            Ok(CalendarFetchResult {
                permission: st.permission,
                calendars,
                events,
            })
        })
    }
}

/// Authoritative server-side coordinator owning the active [`CalendarProvider`] and sync status.
pub struct CalendarManager {
    provider: Arc<dyn CalendarProvider>,
    status: Mutex<CalendarSyncStatus>,
}

impl CalendarManager {
    /// Creates a new [`CalendarManager`] wrapping `provider`.
    #[must_use]
    pub fn new(provider: Arc<dyn CalendarProvider>) -> Self {
        let kind = provider.kind();
        Self {
            provider,
            status: Mutex::new(CalendarSyncStatus {
                provider: kind,
                permission: CalendarPermission::Unknown,
                ..CalendarSyncStatus::default()
            }),
        }
    }

    /// Returns the latest cached [`CalendarSyncStatus`].
    pub async fn status(&self) -> CalendarSyncStatus {
        self.status.lock().await.clone()
    }

    /// Refreshes the cached permission status without prompting the user.
    pub async fn refresh_permission(&self) -> CalendarSyncStatus {
        let perm = self.provider.permission_status().await;
        let mut st = self.status.lock().await;
        st.permission = perm;
        st.clone()
    }

    /// Prompts for OS calendar access and immediately syncs when granted.
    pub async fn request_access(
        &self,
        vault: &Mutex<Vault>,
        events_tx: &broadcast::Sender<VaultEvent>,
    ) -> CalendarSyncStatus {
        match self.provider.request_access().await {
            Ok(perm) => {
                {
                    let mut st = self.status.lock().await;
                    st.permission = perm;
                    st.error = None;
                }
                if perm == CalendarPermission::Authorized {
                    self.sync_now(vault, events_tx).await
                } else {
                    let _ = events_tx.send(VaultEvent::CalendarChanged);
                    self.status().await
                }
            }
            Err(err) => {
                let mut st = self.status.lock().await;
                st.error = Some(err);
                let _ = events_tx.send(VaultEvent::CalendarChanged);
                st.clone()
            }
        }
    }

    /// Fetches `[now - 1 day, now + 14 days]` from the provider when authorized and caches in SQLite.
    pub async fn sync_now(
        &self,
        vault: &Mutex<Vault>,
        events_tx: &broadcast::Sender<VaultEvent>,
    ) -> CalendarSyncStatus {
        let perm = self.provider.permission_status().await;
        if perm != CalendarPermission::Authorized {
            let mut st = self.status.lock().await;
            st.permission = perm;
            let _ = events_tx.send(VaultEvent::CalendarChanged);
            return st.clone();
        }

        let prefs = { vault.lock().await.load_calendar_preferences() };
        if !prefs.enabled {
            let mut st = self.status.lock().await;
            st.permission = perm;
            return st.clone();
        }

        let now = Utc::now();
        let from = now - ChronoDuration::days(1);
        let to = now + ChronoDuration::days(14);
        match self.provider.fetch(from, to).await {
            Ok(res) => {
                let cal_count = res.calendars.len();
                let ev_count = res.events.len();
                let cache_res = {
                    let mut v = vault.lock().await;
                    v.replace_calendar_cache(&res.calendars, &res.events)
                };
                let mut st = self.status.lock().await;
                st.permission = res.permission;
                match cache_res {
                    Ok(()) => {
                        st.last_synced_at = Some(Utc::now().to_rfc3339());
                        st.calendar_count = cal_count;
                        st.event_count = ev_count;
                        st.error = None;
                    }
                    Err(e) => {
                        st.error = Some(e.to_string());
                    }
                }
                let _ = events_tx.send(VaultEvent::CalendarChanged);
                st.clone()
            }
            Err(err) => {
                let mut st = self.status.lock().await;
                st.permission = perm;
                st.error = Some(err);
                let _ = events_tx.send(VaultEvent::CalendarChanged);
                st.clone()
            }
        }
    }
}
