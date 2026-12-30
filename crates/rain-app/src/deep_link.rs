//! Strict parsing for `rain://` URL scheme deep links.
//!
//! Supports `rain://page/<path>`, `rain://sheet/<path>`, `rain://daily[/YYYY-MM-DD]`,
//! `rain://capture?text=...`, and `rain://pair?url=...&code=...`. Pairing URIs share
//! validation with the Connect Device modal via `rain_client::parse_pairing_uri`.

use chrono::NaiveDate;
use rain_client::parse_pairing_uri;
use rain_core::{PagePath, SpreadsheetPath, normalize_tag, parse_daily_date};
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
    /// Quick Capture prefill: note/todo body, destination, mode, and tags.
    Capture {
        text: Option<String>,
        /// `"today"`, `"inbox"`, or a validated vault-relative PagePath.
        target: Option<String>,
        todo: bool,
        tags: Vec<String>,
    },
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
        "capture" => {
            if !raw_path.is_empty() && raw_path != "/" {
                return Err("capture link must not include a path".to_owned());
            }
            if parsed.fragment().is_some_and(|f| !f.is_empty()) {
                return Err("unexpected URL fragment".to_owned());
            }
            parse_capture(parsed.query().unwrap_or(""))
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

fn parse_capture(query: &str) -> Result<RainDeepLink, String> {
    let mut text: Option<String> = None;
    let mut target: Option<String> = None;
    let mut todo = false;
    let mut tags: Vec<String> = Vec::new();
    for (key, value) in parse_strict_query(query)? {
        match key.as_str() {
            "text" => {
                if value.contains('\0') {
                    return Err("capture text cannot contain null bytes".to_owned());
                }
                text = Some(value);
            }
            "target" => target = Some(parse_capture_target(&value)?),
            "todo" => todo = parse_capture_bool(&value)?,
            "tag" | "tags" => {
                for raw in value.split(',') {
                    let token = raw.trim();
                    if token.is_empty() {
                        continue;
                    }
                    let Some(tag) = normalize_tag(token) else {
                        return Err(format!("invalid tag '{token}'"));
                    };
                    if !tags.contains(&tag) {
                        tags.push(tag);
                    }
                }
            }
            other => return Err(format!("unknown capture parameter '{other}'")),
        }
    }
    Ok(RainDeepLink::Capture {
        text,
        target,
        todo,
        tags,
    })
}

fn parse_capture_target(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty capture target".to_owned());
    }
    if trimmed.eq_ignore_ascii_case("today") {
        return Ok("today".to_owned());
    }
    if trimmed.eq_ignore_ascii_case("inbox") {
        return Ok("inbox".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("capture target cannot contain null bytes".to_owned());
    }
    if trimmed.contains('\\') {
        return Err("capture target must use forward slashes".to_owned());
    }
    if trimmed.starts_with('/') {
        return Err("capture target must be relative to the vault".to_owned());
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            return Err("capture target cannot contain empty segments".to_owned());
        }
        if segment == "." || segment == ".." {
            return Err("capture target cannot contain '.' or '..' segments".to_owned());
        }
        if segment.starts_with('.') {
            return Err("capture target cannot reference hidden or internal files".to_owned());
        }
    }
    let path = PagePath::normalize_with_extension(trimmed).map_err(|e| e.to_string())?;
    Ok(path.as_str().to_owned())
}

fn parse_capture_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" | "" => Ok(false),
        _ => Err(format!(
            "invalid todo value '{raw}': expected true or false"
        )),
    }
}

fn parse_strict_query(query: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    if query.is_empty() {
        return Ok(out);
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key_raw, value_raw) = pair.split_once('=').unwrap_or((pair, ""));
        out.push((
            decode_query_component(key_raw)?,
            decode_query_component(value_raw)?,
        ));
    }
    Ok(out)
}

fn decode_query_component(raw: &str) -> Result<String, String> {
    let replaced = raw.replace('+', " ");
    percent_decode(&replaced)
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
    fn parses_capture_links_with_text_target_todo_and_tags() {
        assert_eq!(
            parse_deep_link("rain://capture?text=Buy%20milk&target=today&todo=true&tag=errands")
                .unwrap(),
            RainDeepLink::Capture {
                text: Some("Buy milk".to_owned()),
                target: Some("today".to_owned()),
                todo: true,
                tags: vec!["errands".to_owned()],
            }
        );
        assert_eq!(
            parse_deep_link("rain://capture?text=Note&target=Work/Ideas.md&tags=a,b").unwrap(),
            RainDeepLink::Capture {
                text: Some("Note".to_owned()),
                target: Some("Work/Ideas.md".to_owned()),
                todo: false,
                tags: vec!["a".to_owned(), "b".to_owned()],
            }
        );
        assert_eq!(
            parse_deep_link("rain://capture?target=Inbox&tag=Work&tags=work,daily").unwrap(),
            RainDeepLink::Capture {
                text: None,
                target: Some("inbox".to_owned()),
                todo: false,
                tags: vec!["work".to_owned(), "daily".to_owned()],
            }
        );
        assert_eq!(
            parse_deep_link("rain://capture?text=Line+one&todo=no").unwrap(),
            RainDeepLink::Capture {
                text: Some("Line one".to_owned()),
                target: None,
                todo: false,
                tags: Vec::new(),
            }
        );
        assert!(parse_deep_link("rain://capture?todo=maybe").is_err());
        assert!(parse_deep_link("rain://capture?tag=bad%20tag").is_err());
        assert!(parse_deep_link("rain://capture/extra").is_err());
    }

    #[test]
    fn rejects_traversal_and_internal_capture_targets() {
        for raw in [
            "rain://capture?target=../secret.md",
            "rain://capture?target=%2e%2e/secret.md",
            "rain://capture?target=Work/../../secret.md",
            "rain://capture?target=.rain/local.token",
            "rain://capture?target=.git/config.md",
            "rain://capture?target=%2erain%2flocal.token",
            "rain://capture?target=%2Fetc%2Fpasswd",
            "rain://capture?target=..\\evil.md",
            "rain://capture?target=Null%00byte.md",
            "rain://capture?target=",
        ] {
            assert!(parse_deep_link(raw).is_err(), "expected rejection: {raw:?}");
        }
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
