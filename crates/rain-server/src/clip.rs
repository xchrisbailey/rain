//! Outbound HTML fetching for the web clipper with SSRF-safe redirect handling.

use std::fmt;
use std::time::Duration;

use rain_core::validate_clip_url;

/// Maximum HTML response body accepted for clipping (2 MiB).
pub const MAX_CLIP_BYTES: usize = 2 * 1024 * 1024;

/// Resulting error from fetching a clip URL.
#[derive(Debug, Clone)]
pub enum ClipFetchError {
    /// URL failed scheme/host validation.
    InvalidUrl(String),
    /// Response exceeded the size cap.
    TooLarge(usize),
    /// Upstream server returned a non-success status.
    Upstream(String),
    /// Network or client construction failure.
    Network(String),
}

impl fmt::Display for ClipFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => f.write_str(msg),
            Self::TooLarge(bytes) => write!(
                f,
                "clip response too large: {bytes} bytes exceeds the maximum of {MAX_CLIP_BYTES} bytes"
            ),
            Self::Upstream(msg) => f.write_str(msg),
            Self::Network(msg) => write!(f, "clip fetch failed: {msg}"),
        }
    }
}

impl std::error::Error for ClipFetchError {}

/// Fetches a public HTTP(S) URL as HTML with a 15 s timeout, 2 MiB cap, and redirect SSRF checks.
pub async fn fetch_clip_html(url: &str) -> Result<String, ClipFetchError> {
    validate_clip_url(url, false).map_err(ClipFetchError::InvalidUrl)?;
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        let next = attempt.url().as_str();
        match validate_clip_url(next, false) {
            Ok(_) => attempt.follow(),
            Err(err) => attempt.error(format!("redirect blocked: {err}")),
        }
    });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(policy)
        .user_agent("rain-clipper/0.5")
        .build()
        .map_err(|err| ClipFetchError::Network(err.to_string()))?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|err| ClipFetchError::Network(err.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ClipFetchError::Upstream(format!(
            "upstream returned HTTP {}",
            status.as_u16()
        )));
    }
    if let Some(length) = response.content_length()
        && length as usize > MAX_CLIP_BYTES
    {
        return Err(ClipFetchError::TooLarge(length as usize));
    }
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| ClipFetchError::Network(err.to_string()))?
    {
        if bytes.len() + chunk.len() > MAX_CLIP_BYTES {
            return Err(ClipFetchError::TooLarge(bytes.len() + chunk.len()));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
