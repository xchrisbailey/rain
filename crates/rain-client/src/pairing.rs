//! Parsing for `rain://pair?url=http://<host>:<port>&code=<code>` pairing URIs.

use url::Url;

use crate::error::ClientError;

/// Parsed components of a Rain QR pairing URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPairingUri {
    /// Target server base HTTP(S) URL.
    pub server_url: String,
    /// Single-use pairing code.
    pub code: String,
}

/// Parses and validates a `rain://pair?url=...&code=...` URI.
pub fn parse_pairing_uri(uri: &str) -> Result<ParsedPairingUri, ClientError> {
    let parsed =
        Url::parse(uri.trim()).map_err(|e| ClientError::InvalidPairingUri(e.to_string()))?;
    if parsed.scheme() != "rain" {
        return Err(ClientError::InvalidPairingUri(
            "expected 'rain://' scheme".to_owned(),
        ));
    }
    if parsed.host_str() != Some("pair") {
        return Err(ClientError::InvalidPairingUri(
            "expected 'rain://pair' host".to_owned(),
        ));
    }

    let mut server_url: Option<String> = None;
    let mut code: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "url" => server_url = Some(v.into_owned()),
            "code" => code = Some(v.into_owned()),
            _ => {}
        }
    }

    let raw_url = server_url
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ClientError::InvalidPairingUri("missing 'url' parameter".to_owned()))?;
    let target = Url::parse(&raw_url)
        .map_err(|e| ClientError::InvalidPairingUri(format!("invalid 'url': {e}")))?;
    if target.scheme() != "http" && target.scheme() != "https" {
        return Err(ClientError::InvalidPairingUri(
            "'url' must use http or https".to_owned(),
        ));
    }

    let code = code
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ClientError::InvalidPairingUri("missing 'code' parameter".to_owned()))?;

    Ok(ParsedPairingUri {
        server_url: raw_url.trim_end_matches('/').to_owned(),
        code,
    })
}
