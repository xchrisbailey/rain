//! Platform-agnostic thin typed Rust client for `rain-server`.

pub mod client;
pub mod error;
pub mod pairing;
pub mod types;
pub mod ws;

pub use client::RainClient;
pub use error::ClientError;
pub use pairing::{ParsedPairingUri, parse_pairing_uri};
pub use types::{
    AddTodoResult, BacklinksBundle, CalendarEventsBundle, CalendarStatusBundle, DailyNoteResponse,
    DeviceInfo, HealthInfo, PairClaimInfo, PairStartInfo, SearchResults, TemplatesBundle,
    VaultInfo,
};
pub use ws::EventSubscription;
