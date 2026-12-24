//! Scanning formula text while skipping quoted strings and bracketed references.

pub(crate) fn read_identifier(chars: &[char], start: usize, end: usize) -> Option<usize> {
    if start >= end {
        return None;
    }
    let first = chars[start];
    if !(first.is_alphabetic() || first == '_' || first == '\\') {
        return None;
    }
    let mut index = start + 1;
    while index < end && is_identifier_char(chars[index]) {
        index += 1;
    }
    Some(index)
}

pub(crate) fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '.' | '\\' | '$')
}

pub(crate) fn copy_double_quoted(chars: &[char], index: &mut usize, end: usize, out: &mut String) {
    out.push('"');
    *index += 1;
    while *index < end {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '"' {
            if *index < end && chars[*index] == '"' {
                out.push('"');
                *index += 1;
            } else {
                break;
            }
        }
    }
}

pub(crate) fn copy_single_quoted(chars: &[char], index: &mut usize, end: usize, out: &mut String) {
    out.push('\'');
    *index += 1;
    while *index < end {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '\'' {
            if *index < end && chars[*index] == '\'' {
                out.push('\'');
                *index += 1;
            } else {
                break;
            }
        }
    }
}

pub(crate) fn copy_brackets(chars: &[char], index: &mut usize, end: usize, out: &mut String) {
    let mut depth = 0usize;
    while *index < end {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        // Inside structured references an apostrophe escapes the next character,
        // including escape sequences for brackets.
        if ch == '\'' && *index < end {
            out.push(chars[*index]);
            *index += 1;
            continue;
        }
        if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        }
    }
}
