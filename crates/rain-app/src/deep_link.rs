//! Strict parsing for `rain://` URL scheme deep links.
//!
//! Supports `rain://page/<path>`, `rain://sheet/<path>`, `rain://daily[/YYYY-MM-DD]`,
//! and `rain://pair?url=...&code=...`. Pairing URIs share validation with the
//! Connect Device modal via `rain_client::parse_pairing_uri`.

use chrono::NaiveDate;
use rain_client::parse_pairing_uri;
use rain_core::{PagePath, SpreadsheetPath, parse_daily_date};
use url::Url;

/// A parsed, validated `rain://` deep link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RainDeepLink {
    /// A pairing URI; the code is never claimed without explicit user confirmation.
    Pair {
        raw_uri: String,
        server_url: String,
        code: String,
    },
    /// A vault-relative Page.
    Page(PagePath),
    /// A vault-relative Spreadsheet.
    Spreadsheet(SpreadsheetPath),
    /// Today's or a specific Daily Note date.
    Daily { date: Option<NaiveDate> },
}

/// Parses and strictly validates a `rain://` deep link without panicking on malformed input.
pub fn parse_deep_link(raw: &str) -> Result<RainDeepLink, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty rain:// link".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("link cannot contain null bytes".to_owned());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("malformed URL: {e}"))?;
    if parsed.scheme() != "rain" {
        return Err("expected 'rain://' scheme".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "missing rain:// host".to_owned())?;
    if parsed.port().is_some() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("rain:// links cannot include credentials or a port".to_owned());
    }
    // Use the raw path before `Url` normalizes away `..` segments so traversal is rejected.
    let raw_path = raw_path_of(trimmed);

    match host {
        "pair" => {
            if !raw_path.is_empty() && raw_path != "/" {
                return Err("pair link must not include a path".to_owned());
            }
            let parsed_pair = parse_pairing_uri(trimmed).map_err(|e| e.to_string())?;
            Ok(RainDeepLink::Pair {
                raw_uri: trimmed.to_owned(),
                server_url: parsed_pair.server_url,
                code: parsed_pair.code,
            })
        }
        "page" => {
            reject_query_or_fragment(&parsed)?;
            let decoded = decode_vault_path(raw_path)?;
            let path = PagePath::normalize_with_extension(&decoded).map_err(|e| e.to_string())?;
            Ok(RainDeepLink::Page(path))
        }
        "sheet" => {
            reject_query_or_fragment(&parsed)?;
            let decoded = decode_vault_path(raw_path)?;
            let path =
                SpreadsheetPath::normalize_with_extension(&decoded).map_err(|e| e.to_string())?;
            Ok(RainDeepLink::Spreadsheet(path))
        }
        "daily" => {
            reject_query_or_fragment(&parsed)?;
            if raw_path.is_empty() || raw_path == "/" {
                return Ok(RainDeepLink::Daily { date: None });
            }
            let rest = raw_path
                .strip_prefix('/')
                .ok_or_else(|| "daily link must include a date path".to_owned())?;
            let decoded = percent_decode(rest)?;
            if decoded.is_empty() {
                return Err("empty daily date".to_owned());
            }
            if decoded.contains('/') {
                return Err("daily link must be rain://daily or rain://daily/YYYY-MM-DD".to_owned());
            }
            let date = parse_daily_date(&decoded)
                .map_err(|_| format!("invalid daily date '{decoded}': expected YYYY-MM-DD"))?;
            Ok(RainDeepLink::Daily { date: Some(date) })
        }
        other => Err(format!("unknown rain:// host '{other}'")),
    }
}

fn reject_query_or_fragment(parsed: &Url) -> Result<(), String> {
    if parsed.query().is_some_and(|q| !q.is_empty()) {
        return Err("unexpected query string".to_owned());
    }
    if parsed.fragment().is_some_and(|f| !f.is_empty()) {
        return Err("unexpected URL fragment".to_owned());
    }
    Ok(())
}

/// Extracts the raw path (starting at `/`) before `Url` collapses dot segments.
fn raw_path_of(raw: &str) -> &str {
    let Some((_, after)) = raw.split_once("://") else {
        return "";
    };
    let Some(start) = after.find(['/', '?', '#']) else {
        return "";
    };
    if after.as_bytes()[start] != b'/' {
        return "";
    }
    let rest = &after[start..];
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    &rest[..end]
}

fn decode_vault_path(raw_path: &str) -> Result<String, String> {
    let encoded = raw_path
        .strip_prefix('/')
        .ok_or_else(|| "missing vault-relative path".to_owned())?;
    if encoded.is_empty() {
        return Err("empty vault path".to_owned());
    }
    let decoded = percent_decode(encoded)?;
    if decoded.is_empty() {
        return Err("empty vault path".to_owned());
    }
    if decoded.contains('\0') {
        return Err("path cannot contain null bytes".to_owned());
    }
    if decoded.contains('\\') {
        return Err("path must use forward slashes".to_owned());
    }
    if decoded.starts_with('/') {
        return Err("path must be relative to the vault".to_owned());
    }
    for segment in decoded.split('/') {
        if segment.is_empty() {
            return Err("path cannot contain empty segments".to_owned());
        }
        if segment == "." || segment == ".." {
            return Err("path cannot contain '.' or '..' segments".to_owned());
        }
        if segment.starts_with('.') {
            return Err("path cannot reference hidden or internal files".to_owned());
        }
    }
    Ok(decoded)
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = *bytes
                .get(i + 1)
                .ok_or_else(|| "truncated percent escape".to_owned())?;
            let lo = *bytes
                .get(i + 2)
                .ok_or_else(|| "truncated percent escape".to_owned())?;
            let hi = hex_value(hi).ok_or_else(|| "invalid percent escape".to_owned())?;
            let lo = hex_value(lo).ok_or_else(|| "invalid percent escape".to_owned())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "path is not valid UTF-8".to_owned())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_page_links_with_and_without_extension() {
        assert_eq!(
            parse_deep_link("rain://page/Inbox.md").unwrap(),
            RainDeepLink::Page(PagePath::new("Inbox.md").unwrap())
        );
        assert_eq!(
            parse_deep_link("rain://page/Work/My%20Note.md").unwrap(),
            RainDeepLink::Page(PagePath::new("Work/My Note.md").unwrap())
        );
        assert_eq!(
            parse_deep_link("rain://page/Inbox").unwrap(),
            RainDeepLink::Page(PagePath::new("Inbox.md").unwrap())
        );
    }

    #[test]
    fn parses_spreadsheet_links_with_and_without_extension() {
        assert_eq!(
            parse_deep_link("rain://sheet/Budget.sheet").unwrap(),
            RainDeepLink::Spreadsheet(SpreadsheetPath::new("Budget.sheet").unwrap())
        );
        assert_eq!(
            parse_deep_link("rain://sheet/Work/Q1%20Budget").unwrap(),
            RainDeepLink::Spreadsheet(SpreadsheetPath::new("Work/Q1 Budget.sheet").unwrap())
        );
    }

    #[test]
    fn parses_daily_links() {
        assert_eq!(
            parse_deep_link("rain://daily").unwrap(),
            RainDeepLink::Daily { date: None }
        );
        assert_eq!(
            parse_deep_link("rain://daily/2027-01-15").unwrap(),
            RainDeepLink::Daily {
                date: NaiveDate::from_ymd_opt(2027, 1, 15)
            }
        );
        assert!(parse_deep_link("rain://daily/2027-13-40").is_err());
        assert!(parse_deep_link("rain://daily/not-a-date").is_err());
    }

    #[test]
    fn parses_pairing_links_via_shared_validator() {
        let link = parse_deep_link("rain://pair?url=http://100.64.0.1:7426&code=abc123").unwrap();
        assert_eq!(
            link,
            RainDeepLink::Pair {
                raw_uri: "rain://pair?url=http://100.64.0.1:7426&code=abc123".to_owned(),
                server_url: "http://100.64.0.1:7426".to_owned(),
                code: "abc123".to_owned(),
            }
        );
        assert!(parse_deep_link("rain://pair").is_err());
        assert!(parse_deep_link("rain://pair?url=http://100.64.0.1:7426").is_err());
        assert!(parse_deep_link("rain://pair?code=abc123").is_err());
        assert!(parse_deep_link("rain://pair?url=ftp://100.64.0.1:7426&code=abc").is_err());
        assert!(parse_deep_link("rain://pair/extra?url=http://100.64.0.1:7426&code=abc").is_err());
    }

    #[test]
    fn rejects_bad_schemes_hosts_and_malformed_links() {
        for raw in [
            "",
            "http://example.com/page/Inbox.md",
            "file:///etc/passwd",
            "rain://",
            "rain://unknown/foo",
            "rain://page",
            "rain://page/",
            "rain://sheet/",
            "rain://page/Inbox.md?x=1",
            "rain://page/Inbox.md#frag",
            "rain://page/Bad%ZZ.md",
            "rain://page/Bad%2.md",
            "rain://page:80/Inbox.md",
            "rain://user@page/Inbox.md",
        ] {
            assert!(parse_deep_link(raw).is_err(), "expected rejection: {raw:?}");
        }
    }

    #[test]
    fn rejects_traversal_internal_and_unsafe_paths() {
        for raw in [
            "rain://page/../etc/passwd",
            "rain://page/%2e%2e/secret.md",
            "rain://page/Work/../../secret.md",
            "rain://page/.rain/local.token",
            "rain://page/%2erain/local.token",
            "rain://page/.git/config",
            "rain://page/..\\evil.md",
            "rain://page/%5c..%5cevil.md",
            "rain://page/null%00byte.md",
            "rain://page/%2Fetc%2Fpasswd.md",
            "rain://page/Work//Plan.md",
            "rain://sheet/../evil.sheet",
            "rain://sheet/%2e%2e/evil.sheet",
            "rain://sheet/.rain/state.sheet",
            "rain://sheet/.git/config.sheet",
        ] {
            assert!(parse_deep_link(raw).is_err(), "expected rejection: {raw:?}");
        }
    }
}
