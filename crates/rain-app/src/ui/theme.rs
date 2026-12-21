//! Warm paper Light mode and crisp neutral Dark mode OKLCH theme tokens.

use rain_core::ThemeMode;
use rune::{Color, ColorScheme, RichStyle, oklch, oklcha};

/// Complete semantic color palette for Rain's desktop UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub bg: Color,
    pub sidebar_bg: Color,
    pub surface: Color,
    pub surface_hover: Color,
    pub surface_active: Color,
    pub well: Color,
    pub border: Color,
    pub border_strong: Color,
    pub fg: Color,
    pub fg_muted: Color,
    pub fg_subtle: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub sel: Color,
    pub pill_bg: Color,
    pub pill_fg: Color,
    pub danger: Color,
    pub danger_soft: Color,
    pub success: Color,
    pub warning: Color,
    pub warning_soft: Color,
    pub cta_bg: Color,
    pub cta_bg_hover: Color,
    pub cta_fg: Color,
    pub cta_fg_muted: Color,
    pub card_shadow: Color,
    pub guide_line: Color,
    pub rich_style: RichStyle,
}

impl ThemePalette {
    /// Warm paper Light palette.
    #[must_use]
    pub fn light() -> Self {
        let fg = oklch(0.24, 0.012, 70.0);
        let accent = oklch(0.50, 0.11, 240.0);
        let pill_bg = oklcha(0.50, 0.11, 240.0, 0.12);
        let pill_fg = oklch(0.40, 0.11, 240.0);
        Self {
            is_dark: false,
            bg: oklch(0.985, 0.008, 82.0),
            sidebar_bg: oklch(0.968, 0.007, 82.0),
            surface: oklch(0.995, 0.005, 84.0),
            surface_hover: oklch(0.935, 0.010, 80.0),
            surface_active: oklch(0.922, 0.009, 80.0),
            well: oklch(0.945, 0.009, 80.0),
            border: oklch(0.89, 0.010, 80.0),
            border_strong: oklch(0.80, 0.012, 78.0),
            fg,
            fg_muted: oklch(0.45, 0.012, 72.0),
            fg_subtle: oklch(0.60, 0.010, 74.0),
            accent,
            accent_soft: oklcha(0.50, 0.11, 240.0, 0.14),
            sel: oklcha(0.56, 0.12, 240.0, 0.22),
            pill_bg,
            pill_fg,
            danger: oklch(0.52, 0.18, 25.0),
            danger_soft: oklcha(0.55, 0.16, 25.0, 0.12),
            success: oklch(0.52, 0.14, 150.0),
            warning: oklch(0.58, 0.14, 70.0),
            warning_soft: oklcha(0.75, 0.13, 80.0, 0.20),
            cta_bg: oklch(0.20, 0.012, 70.0),
            cta_bg_hover: oklch(0.27, 0.012, 70.0),
            cta_fg: oklch(0.985, 0.005, 84.0),
            cta_fg_muted: oklcha(0.985, 0.005, 84.0, 0.62),
            card_shadow: Color::BLACK.alpha(0.05),
            guide_line: oklch(0.84, 0.010, 80.0),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.38, 0.09, 25.0)),
                code_bg: oklcha(0.50, 0.02, 75.0, 0.12),
                code_block_bg: oklch(0.955, 0.008, 80.0),
                link: accent,
                quote_bar: oklch(0.74, 0.03, 75.0),
                marker: Some(oklch(0.58, 0.012, 74.0)),
            },
        }
    }

    /// Crisp neutral Dark palette.
    #[must_use]
    pub fn dark() -> Self {
        let fg = oklch(0.92, 0.006, 250.0);
        let accent = oklch(0.72, 0.12, 245.0);
        let pill_bg = oklcha(0.72, 0.12, 245.0, 0.18);
        let pill_fg = oklch(0.82, 0.10, 245.0);
        Self {
            is_dark: true,
            bg: oklch(0.18, 0.007, 255.0),
            sidebar_bg: oklch(0.145, 0.006, 255.0),
            surface: oklch(0.22, 0.008, 255.0),
            surface_hover: oklch(0.25, 0.009, 255.0),
            surface_active: oklch(0.23, 0.010, 255.0),
            well: oklch(0.14, 0.006, 255.0),
            border: oklch(0.27, 0.008, 255.0),
            border_strong: oklch(0.36, 0.010, 255.0),
            fg,
            fg_muted: oklch(0.72, 0.008, 255.0),
            fg_subtle: oklch(0.56, 0.008, 255.0),
            accent,
            accent_soft: oklcha(0.72, 0.12, 245.0, 0.20),
            sel: oklcha(0.68, 0.14, 245.0, 0.30),
            pill_bg,
            pill_fg,
            danger: oklch(0.70, 0.16, 25.0),
            danger_soft: oklcha(0.65, 0.15, 25.0, 0.18),
            success: oklch(0.70, 0.14, 150.0),
            warning: oklch(0.78, 0.13, 75.0),
            warning_soft: oklcha(0.70, 0.13, 75.0, 0.18),
            cta_bg: oklch(0.93, 0.006, 250.0),
            cta_bg_hover: oklch(0.87, 0.008, 250.0),
            cta_fg: oklch(0.15, 0.008, 255.0),
            cta_fg_muted: oklcha(0.15, 0.008, 255.0, 0.55),
            card_shadow: Color::BLACK.alpha(0.28),
            guide_line: oklch(0.30, 0.008, 255.0),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.84, 0.09, 55.0)),
                code_bg: oklcha(0.70, 0.01, 255.0, 0.16),
                code_block_bg: oklch(0.15, 0.007, 255.0),
                link: accent,
                quote_bar: oklch(0.45, 0.02, 250.0),
                marker: Some(oklch(0.58, 0.01, 255.0)),
            },
        }
    }

    /// Resolves the effective palette for `mode` given whether the host environment prefers dark.
    #[must_use]
    pub fn for_mode(mode: ThemeMode, env_dark: bool) -> Self {
        match mode {
            ThemeMode::Light => Self::light(),
            ThemeMode::Dark => Self::dark(),
            ThemeMode::System => {
                if env_dark {
                    Self::dark()
                } else {
                    Self::light()
                }
            }
        }
    }

    /// Returns `(foreground, soft_background)` OKLCH colors for a folder color swatch slug.
    #[must_use]
    pub fn folder_color(&self, slug: Option<&str>) -> (Color, Color) {
        let key = slug.unwrap_or("default");
        if self.is_dark {
            match key {
                "blue" => (oklch(0.76, 0.13, 245.0), oklcha(0.72, 0.13, 245.0, 0.18)),
                "teal" => (oklch(0.78, 0.11, 185.0), oklcha(0.74, 0.11, 185.0, 0.18)),
                "green" => (oklch(0.78, 0.13, 145.0), oklcha(0.74, 0.13, 145.0, 0.18)),
                "amber" => (oklch(0.82, 0.13, 75.0), oklcha(0.78, 0.13, 75.0, 0.18)),
                "coral" => (oklch(0.76, 0.14, 32.0), oklcha(0.72, 0.14, 32.0, 0.18)),
                "violet" => (oklch(0.76, 0.13, 295.0), oklcha(0.72, 0.13, 295.0, 0.18)),
                "rose" => (oklch(0.77, 0.14, 355.0), oklcha(0.73, 0.14, 355.0, 0.18)),
                _ => (self.fg_muted, self.well),
            }
        } else {
            match key {
                "blue" => (oklch(0.49, 0.14, 245.0), oklcha(0.54, 0.14, 245.0, 0.13)),
                "teal" => (oklch(0.48, 0.11, 185.0), oklcha(0.52, 0.11, 185.0, 0.13)),
                "green" => (oklch(0.47, 0.14, 145.0), oklcha(0.52, 0.14, 145.0, 0.13)),
                "amber" => (oklch(0.56, 0.15, 70.0), oklcha(0.66, 0.15, 75.0, 0.16)),
                "coral" => (oklch(0.53, 0.16, 30.0), oklcha(0.58, 0.16, 32.0, 0.13)),
                "violet" => (oklch(0.50, 0.15, 295.0), oklcha(0.55, 0.15, 295.0, 0.13)),
                "rose" => (oklch(0.52, 0.16, 355.0), oklcha(0.56, 0.16, 355.0, 0.13)),
                _ => (self.fg_muted, self.well),
            }
        }
    }
}

/// Curated OKLCH folder color swatches: `(slug, label)`.
pub const FOLDER_COLORS: &[(&str, &str)] = &[
    ("default", "Neutral"),
    ("blue", "Blue"),
    ("teal", "Teal"),
    ("green", "Green"),
    ("amber", "Amber"),
    ("coral", "Coral"),
    ("violet", "Violet"),
    ("rose", "Rose"),
];

/// Maps Rain's [`ThemeMode`] to Rune's native [`ColorScheme`].
#[must_use]
pub fn color_scheme_of(mode: ThemeMode) -> ColorScheme {
    match mode {
        ThemeMode::System => ColorScheme::System,
        ThemeMode::Light => ColorScheme::Light,
        ThemeMode::Dark => ColorScheme::Dark,
    }
}

/// Parses a `#RRGGBB` hex color string (as returned by EventKit) into a Rune [`Color`].
#[must_use]
pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    })
}
