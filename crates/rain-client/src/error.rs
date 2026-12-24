//! Errors returned by [`crate::RainClient`].

use rain_core::{Page, PageRevision, ResultChange, SheetCellRef, SpreadsheetRevision};
use thiserror::Error;

/// Client-side error covering network, auth, conflict, and protocol failures.
#[derive(Debug, Error)]
pub enum ClientError {
    /// HTTP transport error.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    /// WebSocket error.
    #[error("websocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Server rejected authentication (`401 Unauthorized`).
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Rate limited (`429 Too Many Requests`).
    #[error("rate limited: {0}")]
    RateLimited(String),
    /// Requested resource does not exist (`404 Not Found`).
    #[error("not found: {0}")]
    NotFound(String),
    /// Optimistic concurrency mismatch (`409 Conflict`).
    #[error("revision conflict: current revision is {current_rev}")]
    Conflict {
        /// Latest revision persisted on the server.
        current_rev: PageRevision,
        /// Latest page payload returned by the server.
        current_page: Box<Page>,
    },
    /// Spreadsheet revision conflict on one or more cells or a structural change (`409 Conflict`).
    #[error("revision conflict: current revision is {current_rev}: {reason}")]
    SpreadsheetConflict {
        /// Latest revision persisted on the server.
        current_rev: SpreadsheetRevision,
        /// Cells in the batch that changed since `base_rev`.
        cells: Vec<SheetCellRef>,
        /// Why the batch was refused.
        reason: String,
    },
    /// Result check (b) refused cells whose results would change without a legitimate cause.
    #[error("{message}")]
    ResultChangeRefused {
        /// Human-readable explanation naming up to five cells.
        message: String,
        /// Up to five cells whose results would change.
        changes: Vec<ResultChange>,
        /// Total number of cells whose results would change.
        total: usize,
    },
    /// Invalid request (`400 Bad Request`).
    #[error("bad request: {0}")]
    BadRequest(String),
    /// Unexpected HTTP error status.
    #[error("server error ({status}): {message}")]
    Server {
        /// HTTP status code.
        status: u16,
        /// Error message from response body.
        message: String,
    },
    /// Invalid `rain://pair?...` URI.
    #[error("invalid pairing URI: {0}")]
    InvalidPairingUri(String),
    /// URL construction error.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
}
