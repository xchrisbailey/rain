//! JSON envelope formatting and Unicode half-block QR terminal rendering.

use serde::Serialize;
use serde_json::json;

/// Prints a stable success JSON envelope to stdout.
pub fn emit_json_ok<T: Serialize>(data: &T) {
    let env = json!({
        "ok": true,
        "data": data,
    });
    println!(
        "{}",
        serde_json::to_string(&env).unwrap_or_else(|_| r#"{"ok":true,"data":null}"#.to_owned())
    );
}

/// Prints a stable error JSON envelope to stdout.
pub fn emit_json_err(error: &str) {
    let env = json!({
        "ok": false,
        "error": error,
    });
    println!(
        "{}",
        serde_json::to_string(&env)
            .unwrap_or_else(|_| r#"{"ok":false,"error":"serialization error"}"#.to_owned())
    );
}

/// Renders a QR code module matrix as compact Unicode half-blocks with a 1-cell quiet zone.
#[must_use]
pub fn render_qr_unicode(modules: &[Vec<bool>]) -> String {
    let h = modules.len();
    let w = modules.first().map_or(0, Vec::len);
    if h == 0 || w == 0 {
        return String::new();
    }

    let get = |x: isize, y: isize| -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        modules
            .get(y as usize)
            .and_then(|row| row.get(x as usize))
            .copied()
            .unwrap_or(false)
    };

    let mut out = String::new();
    let mut y: isize = -1;
    while y <= h as isize {
        for x in -1..=(w as isize) {
            let top = get(x, y);
            let bottom = get(x, y + 1);
            let ch = match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
        y += 2;
    }
    out
}
