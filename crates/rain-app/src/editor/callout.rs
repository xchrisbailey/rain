//! GFM callout detection (`> [!note]`, `> [!tip]`, `> [!warning]`, ...).
//!
//! Callouts stay 100% standard GFM blockquotes on disk; this module only recognizes the
//! leading marker so the editor can present a semantic callout card around the editable text.

use rune::{Color, Icon, oklch, oklcha};

use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Recognized GFM callout kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl CalloutKind {
    /// All supported callout kinds in menu display order.
    pub const ALL: &'static [Self] = &[
        Self::Note,
        Self::Tip,
        Self::Important,
        Self::Warning,
        Self::Caution,
    ];

    /// Parses the marker token inside `[!...]` case-insensitively.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "note" => Some(Self::Note),
            "tip" => Some(Self::Tip),
            "important" => Some(Self::Important),
            "warning" => Some(Self::Warning),
            "caution" => Some(Self::Caution),
            _ => None,
        }
    }

    /// Uppercase badge label shown in the callout header.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Note => "NOTE",
            Self::Tip => "TIP",
            Self::Important => "IMPORTANT",
            Self::Warning => "WARNING",
            Self::Caution => "CAUTION",
        }
    }

    /// Human-readable default title when the marker has no custom title.
    #[must_use]
    pub const fn default_title(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }

    /// Monoline vector icon for the callout badge.
    #[must_use]
    pub const fn icon(self) -> &'static Icon {
        match self {
            Self::Note => &icons::INFO,
            Self::Tip => &icons::LIGHTBULB,
            Self::Important => &icons::SPARK,
            Self::Warning => &icons::WARNING_TRIANGLE,
            Self::Caution => &icons::STOP_OCTAGON,
        }
    }
}

/// Parsed leading callout marker inside a `Quote` block's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalloutInfo {
    pub kind: CalloutKind,
    pub title: String,
    /// Byte offset in the block text where the body after the title line begins.
    pub body_start: usize,
}

/// `[!note]` at the start of a quote block maps to a callout; ordinary quotes return `None`.
#[must_use]
pub fn parse_callout_prefix(text: &str) -> Option<CalloutInfo> {
    let leading = text.len() - text.trim_start().len();
    let trimmed = &text[leading..];
    let inner = trimmed.strip_prefix("[!")?;
    let close = inner.find(']')?;
    let kind = CalloutKind::parse(&inner[..close])?;
    let marker_end = leading + 2 + close + 1;
    let tail = &text[marker_end..];
    let (first_line, after_first_line) = match tail.find('\n') {
        Some(nl) => (&tail[..nl], marker_end + nl + 1),
        None => (tail, text.len()),
    };
    let trimmed_title = first_line.trim();
    let title = if trimmed_title.is_empty() {
        kind.default_title().to_owned()
    } else {
        trimmed_title.to_owned()
    };
    Some(CalloutInfo {
        kind,
        title,
        body_start: after_first_line,
    })
}

/// Theme-aware semantic colors for a callout card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalloutStyle {
    pub bg: Color,
    pub bar: Color,
    pub border: Color,
}

/// Resolves crisp Light/Dark semantic callout colors from the active palette.
#[must_use]
pub fn callout_style(kind: CalloutKind, palette: &ThemePalette) -> CalloutStyle {
    let dark = palette.is_dark;
    let (bar, bg) = match kind {
        CalloutKind::Note => (palette.accent, palette.accent_soft),
        CalloutKind::Tip => {
            let bg = if dark {
                oklcha(0.72, 0.12, 150.0, 0.18)
            } else {
                oklcha(0.66, 0.13, 150.0, 0.12)
            };
            (palette.success, bg)
        }
        CalloutKind::Important => {
            let (bar, bg) = if dark {
                (oklch(0.78, 0.12, 285.0), oklcha(0.72, 0.13, 285.0, 0.20))
            } else {
                (oklch(0.55, 0.15, 285.0), oklcha(0.55, 0.15, 285.0, 0.11))
            };
            (bar, bg)
        }
        CalloutKind::Warning => (palette.warning, palette.warning_soft),
        CalloutKind::Caution => (palette.danger, palette.danger_soft),
    };
    CalloutStyle {
        bg,
        bar,
        border: bar.alpha(0.35),
    }
}
