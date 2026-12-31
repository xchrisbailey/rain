//! Multi-preset OKLCH theme palettes and native Rune surface helpers for Rain.
//!
//! Four orthogonal aesthetic presets (`Atelier`, `Sunshower`, `Cloudberry`, `Greenhouse`)
//! pair with `ThemeMode` (`System | Light | Dark`).

use std::f32::consts::FRAC_PI_4;

use rain_core::{CondFormatTone, NamedColor, ProseFont, ProseSize, ThemeMode, ThemePreset};
use rune::{
    BackdropBlur, Color, ColorScheme, El, Family, RichStyle, Shadow, TextStyle, el, oklch, oklcha,
};

/// Soft radial atmospheric orb painted behind frosted-glass panels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropOrb {
    pub center: [f32; 2],
    pub radius: [f32; 2],
    pub color: Color,
}

/// Editorial serif family used when the person chooses Serif prose typography.
const SERIF_PROSE_FAMILY: Family = Family::Named("New York, Georgia, serif");

/// Editorial prose typography scale for the Editor and Split View reading pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProseTypography {
    /// Maximum reading measure width (~65–72 characters per line).
    pub measure_max_w: f32,
    /// Page title input style.
    pub page_title: TextStyle,
    /// Level-1 heading style.
    pub h1: TextStyle,
    /// Level-2 heading style.
    pub h2: TextStyle,
    /// Level-3 heading style.
    pub h3: TextStyle,
    /// Level-4 and deeper heading style.
    pub h4_plus: TextStyle,
    /// Paragraph body text style.
    pub body: TextStyle,
    /// List item text style.
    pub list_item: TextStyle,
    /// Blockquote text style.
    pub quote: TextStyle,
    /// Callout body text style.
    pub callout: TextStyle,
    /// Code block text style.
    pub code: TextStyle,
    /// Bullet and numbered list marker style.
    pub list_marker: TextStyle,
}

/// Complete semantic color, surface, geometry, and typography palette for Rain's desktop UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemePalette {
    pub preset: ThemePreset,
    pub is_dark: bool,
    pub bg: Color,
    pub bg_gradient: Option<(f32, Color, Color, Color)>,
    pub backdrop_orbs: [Option<BackdropOrb>; 4],
    pub sidebar_bg: Color,
    pub surface: Color,
    pub modal_surface: Color,
    pub modal_backdrop: Color,
    pub surface_hover: Color,
    pub surface_active: Color,
    pub well: Color,
    pub border: Color,
    pub border_strong: Color,
    pub border_rim_top: Option<Color>,
    pub border_rim_bottom: Option<Color>,
    pub card_border_width: f32,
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
    pub cta_gradient: Option<(f32, Color, Color)>,
    pub cta_border: Option<Color>,
    pub cta_shadows: [Option<Shadow>; 3],
    pub progress_gradient: Option<(Color, Color, Color)>,
    pub card_shadow: Color,
    pub card_shadows: [Option<Shadow>; 4],
    pub sidebar_shadows: [Option<Shadow>; 4],
    pub nav_active_shadows: [Option<Shadow>; 2],
    pub glass_blur: f32,
    pub glass_saturate: f32,
    pub quote_bg: Color,
    pub quote_bar_bottom: Option<Color>,
    pub checkbox_checked_bg: Color,
    pub floating_sidebar: bool,
    pub sidebar_inset: f32,
    pub sidebar_radius: f32,
    pub card_radius: f32,
    pub well_radius: f32,
    pub control_radius: f32,
    pub cta_radius: f32,
    pub badge_radius: f32,
    pub checkbox_radius: f32,
    pub continuous_corners: bool,
    pub display_family: Family,
    pub ui_family: Family,
    pub guide_line: Color,
    pub rich_style: RichStyle,
}

const fn shadow_outer(y: f32, blur: f32, color: Color) -> Shadow {
    Shadow {
        x: 0.0,
        y,
        blur,
        spread: 0.0,
        color,
        inset: false,
    }
}

const fn shadow_inset(y: f32, blur: f32, color: Color) -> Shadow {
    Shadow {
        x: 0.0,
        y,
        blur,
        spread: 0.0,
        color,
        inset: true,
    }
}

impl ThemePalette {
    /// Warm paper Light palette (Atelier / Studio baseline).
    #[must_use]
    pub fn light() -> Self {
        Self::atelier_light()
    }

    /// Crisp neutral Dark palette (Atelier / Studio baseline).
    #[must_use]
    pub fn dark() -> Self {
        Self::atelier_dark()
    }

    /// Resolves the effective palette for `preset` and `mode`.
    #[must_use]
    pub fn for_theme(preset: ThemePreset, mode: ThemeMode, env_dark: bool) -> Self {
        let is_dark = match mode {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => env_dark,
        };
        match (preset, is_dark) {
            (ThemePreset::Atelier, false) => Self::atelier_light(),
            (ThemePreset::Atelier, true) => Self::atelier_dark(),
            (ThemePreset::Sunshower, false) => Self::sunshower_light(),
            (ThemePreset::Sunshower, true) => Self::sunshower_dark(),
            (ThemePreset::Cloudberry, false) => Self::cloudberry_light(),
            (ThemePreset::Cloudberry, true) => Self::cloudberry_dark(),
            (ThemePreset::Greenhouse, false) => Self::greenhouse_light(),
            (ThemePreset::Greenhouse, true) => Self::greenhouse_dark(),
        }
    }

    /// Resolves the effective Atelier palette for `mode` given whether the host environment prefers dark.
    #[must_use]
    pub fn for_mode(mode: ThemeMode, env_dark: bool) -> Self {
        Self::for_theme(ThemePreset::Atelier, mode, env_dark)
    }

    /// Warm paper Light palette (Atelier).
    #[must_use]
    pub fn atelier_light() -> Self {
        let fg = oklch(0.24, 0.012, 70.0);
        let accent = oklch(0.50, 0.11, 240.0);
        let pill_bg = oklcha(0.50, 0.11, 240.0, 0.12);
        let pill_fg = oklch(0.40, 0.11, 240.0);
        let card_shadow = Color::BLACK.alpha(0.05);
        Self {
            preset: ThemePreset::Atelier,
            is_dark: false,
            bg: oklch(0.985, 0.008, 82.0),
            bg_gradient: None,
            backdrop_orbs: [None; 4],
            sidebar_bg: oklch(0.968, 0.007, 82.0),
            surface: oklch(0.995, 0.005, 84.0),
            modal_surface: oklch(0.995, 0.005, 84.0),
            modal_backdrop: Color::BLACK.alpha(0.42),
            surface_hover: oklch(0.935, 0.010, 80.0),
            surface_active: oklch(0.922, 0.009, 80.0),
            well: oklch(0.945, 0.009, 80.0),
            border: oklch(0.89, 0.010, 80.0),
            border_strong: oklch(0.80, 0.012, 78.0),
            border_rim_top: None,
            border_rim_bottom: None,
            card_border_width: 1.0,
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
            cta_gradient: None,
            cta_border: None,
            cta_shadows: [Some(shadow_outer(1.0, 3.0, card_shadow)), None, None],
            progress_gradient: None,
            card_shadow,
            card_shadows: [Some(shadow_outer(1.0, 4.0, card_shadow)), None, None, None],
            sidebar_shadows: [None; 4],
            nav_active_shadows: [None; 2],
            glass_blur: 0.0,
            glass_saturate: 1.0,
            quote_bg: Color::TRANSPARENT,
            quote_bar_bottom: None,
            checkbox_checked_bg: accent,
            floating_sidebar: false,
            sidebar_inset: 0.0,
            sidebar_radius: 0.0,
            card_radius: 12.0,
            well_radius: 8.0,
            control_radius: 7.0,
            cta_radius: 9.0,
            badge_radius: 6.0,
            checkbox_radius: 4.0,
            continuous_corners: false,
            display_family: Family::Named("New York, Georgia, serif"),
            ui_family: Family::Sans,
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

    /// Crisp neutral Dark palette (Atelier).
    #[must_use]
    pub fn atelier_dark() -> Self {
        let fg = oklch(0.92, 0.006, 250.0);
        let accent = oklch(0.72, 0.12, 245.0);
        let pill_bg = oklcha(0.72, 0.12, 245.0, 0.18);
        let pill_fg = oklch(0.82, 0.10, 245.0);
        let card_shadow = Color::BLACK.alpha(0.28);
        Self {
            preset: ThemePreset::Atelier,
            is_dark: true,
            bg: oklch(0.18, 0.007, 255.0),
            bg_gradient: None,
            backdrop_orbs: [None; 4],
            sidebar_bg: oklch(0.145, 0.006, 255.0),
            surface: oklch(0.22, 0.008, 255.0),
            modal_surface: oklch(0.22, 0.008, 255.0),
            modal_backdrop: Color::BLACK.alpha(0.42),
            surface_hover: oklch(0.25, 0.009, 255.0),
            surface_active: oklch(0.23, 0.010, 255.0),
            well: oklch(0.14, 0.006, 255.0),
            border: oklch(0.27, 0.008, 255.0),
            border_strong: oklch(0.36, 0.010, 255.0),
            border_rim_top: None,
            border_rim_bottom: None,
            card_border_width: 1.0,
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
            cta_gradient: None,
            cta_border: None,
            cta_shadows: [Some(shadow_outer(1.0, 3.0, card_shadow)), None, None],
            progress_gradient: None,
            card_shadow,
            card_shadows: [Some(shadow_outer(1.0, 4.0, card_shadow)), None, None, None],
            sidebar_shadows: [None; 4],
            nav_active_shadows: [None; 2],
            glass_blur: 0.0,
            glass_saturate: 1.0,
            quote_bg: Color::TRANSPARENT,
            quote_bar_bottom: None,
            checkbox_checked_bg: accent,
            floating_sidebar: false,
            sidebar_inset: 0.0,
            sidebar_radius: 0.0,
            card_radius: 12.0,
            well_radius: 8.0,
            control_radius: 7.0,
            cta_radius: 9.0,
            badge_radius: 6.0,
            checkbox_radius: 4.0,
            continuous_corners: false,
            display_family: Family::Named("New York, Georgia, serif"),
            ui_family: Family::Sans,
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

    /// Dreamy frosted-glass Light palette (Sunshower Glass).
    #[must_use]
    pub fn sunshower_light() -> Self {
        let fg = oklch(0.28, 0.045, 290.0);
        let accent = oklch(0.58, 0.16, 276.0);
        let cta_top = oklch(0.67, 0.15, 272.0);
        let cta_bot = oklch(0.72, 0.14, 305.0);
        let ambient = oklcha(0.56, 0.09, 286.0, 0.16);
        let ambient_tight = oklcha(0.56, 0.09, 286.0, 0.08);
        let white_rim = Color::WHITE.alpha(0.90);
        let card_shadows = [
            Some(shadow_outer(12.0, 30.0, ambient)),
            Some(shadow_outer(2.0, 6.0, ambient_tight)),
            Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.92))),
            None,
        ];
        Self {
            preset: ThemePreset::Sunshower,
            is_dark: false,
            bg: oklch(0.968, 0.018, 298.0),
            bg_gradient: Some((
                3.0 * FRAC_PI_4,
                oklch(0.965, 0.022, 308.0),
                oklch(0.968, 0.020, 252.0),
                oklch(0.975, 0.020, 168.0),
            )),
            backdrop_orbs: [
                Some(BackdropOrb {
                    center: [0.12, 0.12],
                    radius: [440.0, 380.0],
                    color: oklcha(0.90, 0.08, 42.0, 0.78),
                }),
                Some(BackdropOrb {
                    center: [0.88, 0.18],
                    radius: [480.0, 420.0],
                    color: oklcha(0.91, 0.08, 236.0, 0.80),
                }),
                Some(BackdropOrb {
                    center: [0.36, 0.90],
                    radius: [460.0, 390.0],
                    color: oklcha(0.89, 0.09, 296.0, 0.74),
                }),
                Some(BackdropOrb {
                    center: [0.84, 0.84],
                    radius: [380.0, 340.0],
                    color: oklcha(0.93, 0.07, 164.0, 0.68),
                }),
            ],
            sidebar_bg: Color::WHITE.alpha(0.58),
            surface: Color::WHITE.alpha(0.60),
            modal_surface: oklcha(0.985, 0.014, 296.0, 0.92),
            modal_backdrop: oklcha(0.28, 0.06, 286.0, 0.28),
            surface_hover: Color::WHITE.alpha(0.76),
            surface_active: Color::WHITE.alpha(0.82),
            well: Color::WHITE.alpha(0.54),
            border: oklcha(0.78, 0.055, 286.0, 0.38),
            border_strong: oklcha(0.70, 0.075, 282.0, 0.52),
            border_rim_top: Some(white_rim),
            border_rim_bottom: Some(oklcha(0.76, 0.06, 286.0, 0.42)),
            card_border_width: 1.0,
            fg,
            fg_muted: oklch(0.45, 0.045, 288.0),
            fg_subtle: oklch(0.58, 0.038, 288.0),
            accent,
            accent_soft: oklcha(0.67, 0.14, 275.0, 0.16),
            sel: oklcha(0.70, 0.14, 278.0, 0.24),
            pill_bg: oklcha(0.74, 0.12, 302.0, 0.20),
            pill_fg: oklch(0.46, 0.15, 288.0),
            danger: oklch(0.54, 0.18, 18.0),
            danger_soft: oklcha(0.65, 0.15, 18.0, 0.16),
            success: oklch(0.56, 0.13, 162.0),
            warning: oklch(0.60, 0.14, 65.0),
            warning_soft: oklcha(0.82, 0.11, 75.0, 0.24),
            cta_bg: cta_top,
            cta_bg_hover: oklch(0.63, 0.16, 274.0),
            cta_fg: Color::WHITE,
            cta_fg_muted: Color::WHITE.alpha(0.78),
            cta_gradient: Some((2.356, cta_top, cta_bot)),
            cta_border: Some(Color::WHITE.alpha(0.40)),
            cta_shadows: [
                Some(shadow_outer(8.0, 20.0, oklcha(0.64, 0.16, 276.0, 0.32))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.48))),
                None,
            ],
            progress_gradient: Some((cta_top, cta_bot, oklch(0.79, 0.13, 350.0))),
            card_shadow: ambient,
            card_shadows,
            sidebar_shadows: [
                Some(shadow_outer(14.0, 34.0, ambient)),
                Some(shadow_outer(2.0, 8.0, ambient_tight)),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.92))),
                None,
            ],
            nav_active_shadows: [
                Some(shadow_outer(4.0, 12.0, oklcha(0.58, 0.09, 286.0, 0.14))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.95))),
            ],
            glass_blur: 22.0,
            glass_saturate: 1.65,
            quote_bg: Color::WHITE.alpha(0.46),
            quote_bar_bottom: Some(oklch(0.79, 0.13, 350.0)),
            checkbox_checked_bg: cta_top,
            floating_sidebar: true,
            sidebar_inset: 10.0,
            sidebar_radius: 20.0,
            card_radius: 18.0,
            well_radius: 13.0,
            control_radius: 11.0,
            cta_radius: 13.0,
            badge_radius: 999.0,
            checkbox_radius: 6.0,
            continuous_corners: true,
            display_family: Family::Named("New York, Georgia, serif"),
            ui_family: Family::Named("SF Pro Rounded, -apple-system, sans-serif"),
            guide_line: oklcha(0.74, 0.05, 288.0, 0.50),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.46, 0.14, 300.0)),
                code_bg: oklcha(0.74, 0.10, 290.0, 0.16),
                code_block_bg: oklcha(0.95, 0.024, 292.0, 0.72),
                link: accent,
                quote_bar: cta_top,
                marker: Some(oklch(0.60, 0.05, 288.0)),
            },
        }
    }

    /// Dreamy twilight-aurora Dark palette (Sunshower Glass).
    #[must_use]
    pub fn sunshower_dark() -> Self {
        let fg = oklch(0.95, 0.022, 290.0);
        let accent = oklch(0.79, 0.11, 282.0);
        let cta_top = oklch(0.72, 0.13, 276.0);
        let cta_bot = oklch(0.77, 0.12, 304.0);
        let ambient = Color::BLACK.alpha(0.42);
        let glass_surface = oklcha(0.28, 0.048, 286.0, 0.52);
        Self {
            preset: ThemePreset::Sunshower,
            is_dark: true,
            bg: oklch(0.18, 0.042, 286.0),
            bg_gradient: Some((
                3.0 * FRAC_PI_4,
                oklch(0.18, 0.042, 286.0),
                oklch(0.19, 0.040, 265.0),
                oklch(0.20, 0.036, 224.0),
            )),
            backdrop_orbs: [
                Some(BackdropOrb {
                    center: [0.12, 0.14],
                    radius: [440.0, 380.0],
                    color: oklcha(0.36, 0.11, 338.0, 0.65),
                }),
                Some(BackdropOrb {
                    center: [0.88, 0.18],
                    radius: [480.0, 420.0],
                    color: oklcha(0.36, 0.08, 228.0, 0.70),
                }),
                Some(BackdropOrb {
                    center: [0.36, 0.90],
                    radius: [460.0, 390.0],
                    color: oklcha(0.35, 0.11, 296.0, 0.72),
                }),
                Some(BackdropOrb {
                    center: [0.82, 0.86],
                    radius: [360.0, 320.0],
                    color: oklcha(0.34, 0.06, 196.0, 0.54),
                }),
            ],
            sidebar_bg: oklcha(0.26, 0.048, 286.0, 0.54),
            surface: glass_surface,
            modal_surface: oklcha(0.24, 0.046, 286.0, 0.92),
            modal_backdrop: oklcha(0.10, 0.03, 286.0, 0.52),
            surface_hover: Color::WHITE.alpha(0.14),
            surface_active: Color::WHITE.alpha(0.18),
            well: oklcha(0.16, 0.042, 286.0, 0.50),
            border: Color::WHITE.alpha(0.14),
            border_strong: Color::WHITE.alpha(0.24),
            border_rim_top: Some(Color::WHITE.alpha(0.24)),
            border_rim_bottom: Some(Color::WHITE.alpha(0.08)),
            card_border_width: 1.0,
            fg,
            fg_muted: oklch(0.80, 0.045, 290.0),
            fg_subtle: oklch(0.65, 0.050, 290.0),
            accent,
            accent_soft: oklcha(0.75, 0.12, 282.0, 0.22),
            sel: oklcha(0.72, 0.14, 284.0, 0.30),
            pill_bg: oklcha(0.78, 0.12, 302.0, 0.24),
            pill_fg: oklch(0.88, 0.09, 296.0),
            danger: oklch(0.74, 0.15, 18.0),
            danger_soft: oklcha(0.66, 0.15, 18.0, 0.22),
            success: oklch(0.81, 0.12, 162.0),
            warning: oklch(0.82, 0.12, 74.0),
            warning_soft: oklcha(0.70, 0.12, 75.0, 0.22),
            cta_bg: cta_top,
            cta_bg_hover: oklch(0.77, 0.12, 280.0),
            cta_fg: oklch(0.18, 0.05, 286.0),
            cta_fg_muted: oklcha(0.18, 0.05, 286.0, 0.65),
            cta_gradient: Some((2.356, cta_top, cta_bot)),
            cta_border: Some(Color::WHITE.alpha(0.30)),
            cta_shadows: [
                Some(shadow_outer(8.0, 22.0, oklcha(0.68, 0.15, 280.0, 0.34))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.45))),
                None,
            ],
            progress_gradient: Some((cta_top, cta_bot, oklch(0.82, 0.11, 348.0))),
            card_shadow: ambient,
            card_shadows: [
                Some(shadow_outer(14.0, 32.0, ambient)),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.20))),
                None,
                None,
            ],
            sidebar_shadows: [
                Some(shadow_outer(16.0, 36.0, Color::BLACK.alpha(0.46))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.22))),
                None,
                None,
            ],
            nav_active_shadows: [
                Some(shadow_outer(4.0, 12.0, Color::BLACK.alpha(0.26))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.22))),
            ],
            glass_blur: 22.0,
            glass_saturate: 1.65,
            quote_bg: Color::WHITE.alpha(0.07),
            quote_bar_bottom: Some(oklch(0.82, 0.11, 348.0)),
            checkbox_checked_bg: cta_top,
            floating_sidebar: true,
            sidebar_inset: 10.0,
            sidebar_radius: 20.0,
            card_radius: 18.0,
            well_radius: 13.0,
            control_radius: 11.0,
            cta_radius: 13.0,
            badge_radius: 999.0,
            checkbox_radius: 6.0,
            continuous_corners: true,
            display_family: Family::Named("New York, Georgia, serif"),
            ui_family: Family::Named("SF Pro Rounded, -apple-system, sans-serif"),
            guide_line: Color::WHITE.alpha(0.18),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.86, 0.10, 340.0)),
                code_bg: oklcha(0.76, 0.06, 290.0, 0.18),
                code_block_bg: oklcha(0.15, 0.04, 286.0, 0.66),
                link: accent,
                quote_bar: cta_top,
                marker: Some(oklch(0.68, 0.05, 290.0)),
            },
        }
    }

    /// Tactile glossy-acrylic Light palette (Cloudberry Plush).
    #[must_use]
    pub fn cloudberry_light() -> Self {
        let fg = oklch(0.32, 0.055, 340.0);
        let accent = oklch(0.60, 0.17, 2.0);
        let cta_top = oklch(0.78, 0.13, 6.0);
        let cta_bot = oklch(0.66, 0.17, 2.0);
        let ledge = oklcha(0.78, 0.065, 336.0, 0.46);
        let float_sh = oklcha(0.65, 0.085, 334.0, 0.18);
        let card_shadows = [
            Some(shadow_outer(4.0, 0.0, ledge)),
            Some(shadow_outer(12.0, 24.0, float_sh)),
            Some(shadow_inset(2.0, 1.0, Color::WHITE.alpha(0.95))),
            Some(shadow_inset(-3.0, 6.0, oklcha(0.82, 0.06, 336.0, 0.22))),
        ];
        Self {
            preset: ThemePreset::Cloudberry,
            is_dark: false,
            bg: oklch(0.96, 0.025, 342.0),
            bg_gradient: Some((
                3.0 * FRAC_PI_4,
                oklch(0.965, 0.026, 62.0),
                oklch(0.955, 0.028, 340.0),
                oklch(0.962, 0.022, 206.0),
            )),
            backdrop_orbs: [
                Some(BackdropOrb {
                    center: [0.86, 0.12],
                    radius: [400.0, 340.0],
                    color: oklcha(0.88, 0.08, 358.0, 0.56),
                }),
                Some(BackdropOrb {
                    center: [0.12, 0.88],
                    radius: [380.0, 320.0],
                    color: oklcha(0.92, 0.08, 72.0, 0.56),
                }),
                Some(BackdropOrb {
                    center: [0.88, 0.88],
                    radius: [380.0, 320.0],
                    color: oklcha(0.91, 0.07, 180.0, 0.58),
                }),
                None,
            ],
            sidebar_bg: Color::WHITE.alpha(0.76),
            surface: Color::WHITE.alpha(0.78),
            modal_surface: oklcha(0.99, 0.012, 342.0, 0.96),
            modal_backdrop: oklcha(0.32, 0.06, 340.0, 0.28),
            surface_hover: oklcha(0.98, 0.02, 346.0, 0.90),
            surface_active: oklcha(0.95, 0.04, 346.0, 0.95),
            well: oklcha(0.965, 0.022, 340.0, 0.82),
            border: oklcha(0.84, 0.055, 340.0, 0.48),
            border_strong: oklcha(0.76, 0.075, 342.0, 0.58),
            border_rim_top: Some(Color::WHITE.alpha(0.96)),
            border_rim_bottom: Some(oklcha(0.86, 0.05, 338.0, 0.72)),
            card_border_width: 1.5,
            fg,
            fg_muted: oklch(0.49, 0.055, 338.0),
            fg_subtle: oklch(0.62, 0.045, 338.0),
            accent,
            accent_soft: oklcha(0.68, 0.16, 4.0, 0.16),
            sel: oklcha(0.74, 0.14, 4.0, 0.26),
            pill_bg: oklcha(0.80, 0.11, 358.0, 0.28),
            pill_fg: oklch(0.46, 0.15, 2.0),
            danger: oklch(0.55, 0.19, 20.0),
            danger_soft: oklcha(0.66, 0.16, 20.0, 0.18),
            success: oklch(0.58, 0.14, 158.0),
            warning: oklch(0.62, 0.15, 65.0),
            warning_soft: oklcha(0.85, 0.11, 75.0, 0.28),
            cta_bg: cta_bot,
            cta_bg_hover: oklch(0.62, 0.18, 2.0),
            cta_fg: Color::WHITE,
            cta_fg_muted: Color::WHITE.alpha(0.82),
            cta_gradient: Some((std::f32::consts::PI, cta_top, cta_bot)),
            cta_border: Some(Color::WHITE.alpha(0.48)),
            cta_shadows: [
                Some(shadow_outer(3.0, 0.0, oklch(0.52, 0.17, 2.0))),
                Some(shadow_outer(10.0, 18.0, oklcha(0.66, 0.17, 2.0, 0.34))),
                Some(shadow_inset(2.0, 1.0, Color::WHITE.alpha(0.52))),
            ],
            progress_gradient: Some((
                oklch(0.75, 0.13, 158.0),
                oklch(0.82, 0.12, 160.0),
                oklch(0.80, 0.12, 162.0),
            )),
            card_shadow: float_sh,
            card_shadows,
            sidebar_shadows: [
                Some(shadow_outer(5.0, 0.0, ledge)),
                Some(shadow_outer(14.0, 26.0, float_sh)),
                Some(shadow_inset(2.0, 1.0, Color::WHITE.alpha(0.95))),
                Some(shadow_inset(-3.0, 6.0, oklcha(0.82, 0.06, 336.0, 0.24))),
            ],
            nav_active_shadows: [
                Some(shadow_outer(3.0, 0.0, oklcha(0.78, 0.09, 348.0, 0.44))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.95))),
            ],
            glass_blur: 14.0,
            glass_saturate: 1.45,
            quote_bg: oklcha(0.97, 0.025, 50.0, 0.72),
            quote_bar_bottom: Some(cta_top),
            checkbox_checked_bg: oklch(0.72, 0.14, 158.0),
            floating_sidebar: true,
            sidebar_inset: 10.0,
            sidebar_radius: 22.0,
            card_radius: 20.0,
            well_radius: 15.0,
            control_radius: 14.0,
            cta_radius: 18.0,
            badge_radius: 999.0,
            checkbox_radius: 7.0,
            continuous_corners: true,
            display_family: Family::Named("SF Pro Rounded, Avenir Next Rounded, sans-serif"),
            ui_family: Family::Named("SF Pro Rounded, -apple-system, sans-serif"),
            guide_line: oklcha(0.78, 0.06, 338.0, 0.55),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.48, 0.16, 355.0)),
                code_bg: oklcha(0.82, 0.09, 352.0, 0.22),
                code_block_bg: oklcha(0.955, 0.028, 336.0, 0.85),
                link: accent,
                quote_bar: cta_top,
                marker: Some(oklch(0.62, 0.06, 338.0)),
            },
        }
    }

    /// Cozy plum-berry dusk Dark palette (Cloudberry Plush).
    #[must_use]
    pub fn cloudberry_dark() -> Self {
        let fg = oklch(0.96, 0.022, 342.0);
        let accent = oklch(0.78, 0.14, 358.0);
        let cta_top = oklch(0.78, 0.13, 6.0);
        let cta_bot = oklch(0.65, 0.17, 2.0);
        let ledge = Color::BLACK.alpha(0.56);
        let float_sh = Color::BLACK.alpha(0.36);
        let card_shadows = [
            Some(shadow_outer(4.0, 0.0, ledge)),
            Some(shadow_outer(14.0, 26.0, float_sh)),
            Some(shadow_inset(1.5, 0.0, oklcha(0.92, 0.04, 342.0, 0.24))),
            Some(shadow_inset(-3.0, 6.0, Color::BLACK.alpha(0.28))),
        ];
        Self {
            preset: ThemePreset::Cloudberry,
            is_dark: true,
            bg: oklch(0.20, 0.045, 326.0),
            bg_gradient: Some((
                3.0 * FRAC_PI_4,
                oklch(0.20, 0.045, 326.0),
                oklch(0.22, 0.050, 332.0),
                oklch(0.22, 0.040, 256.0),
            )),
            backdrop_orbs: [
                Some(BackdropOrb {
                    center: [0.86, 0.12],
                    radius: [380.0, 340.0],
                    color: oklcha(0.36, 0.11, 344.0, 0.48),
                }),
                Some(BackdropOrb {
                    center: [0.12, 0.88],
                    radius: [340.0, 300.0],
                    color: oklcha(0.34, 0.07, 52.0, 0.42),
                }),
                Some(BackdropOrb {
                    center: [0.86, 0.88],
                    radius: [380.0, 340.0],
                    color: oklcha(0.34, 0.07, 224.0, 0.50),
                }),
                None,
            ],
            sidebar_bg: oklcha(0.29, 0.056, 330.0, 0.72),
            surface: oklcha(0.30, 0.056, 330.0, 0.70),
            modal_surface: oklcha(0.28, 0.052, 330.0, 0.95),
            modal_backdrop: Color::BLACK.alpha(0.50),
            surface_hover: oklcha(0.36, 0.062, 334.0, 0.78),
            surface_active: oklcha(0.68, 0.13, 355.0, 0.24),
            well: oklcha(0.20, 0.048, 326.0, 0.68),
            border: oklcha(0.88, 0.05, 342.0, 0.20),
            border_strong: oklcha(0.88, 0.06, 342.0, 0.28),
            border_rim_top: Some(oklcha(0.92, 0.04, 342.0, 0.24)),
            border_rim_bottom: Some(oklcha(0.84, 0.04, 338.0, 0.12)),
            card_border_width: 1.5,
            fg,
            fg_muted: oklch(0.80, 0.052, 340.0),
            fg_subtle: oklch(0.66, 0.052, 338.0),
            accent,
            accent_soft: oklcha(0.75, 0.14, 356.0, 0.22),
            sel: oklcha(0.75, 0.15, 356.0, 0.30),
            pill_bg: oklcha(0.76, 0.13, 358.0, 0.24),
            pill_fg: oklch(0.88, 0.09, 354.0),
            danger: oklch(0.74, 0.16, 20.0),
            danger_soft: oklcha(0.66, 0.15, 20.0, 0.22),
            success: oklch(0.81, 0.13, 158.0),
            warning: oklch(0.82, 0.12, 74.0),
            warning_soft: oklcha(0.72, 0.12, 75.0, 0.22),
            cta_bg: cta_bot,
            cta_bg_hover: oklch(0.70, 0.16, 2.0),
            cta_fg: oklch(0.19, 0.05, 340.0),
            cta_fg_muted: oklcha(0.19, 0.05, 340.0, 0.68),
            cta_gradient: Some((std::f32::consts::PI, cta_top, cta_bot)),
            cta_border: Some(oklcha(0.95, 0.03, 350.0, 0.35)),
            cta_shadows: [
                Some(shadow_outer(3.0, 0.0, oklch(0.42, 0.16, 2.0))),
                Some(shadow_outer(10.0, 20.0, oklcha(0.66, 0.17, 2.0, 0.30))),
                Some(shadow_inset(2.0, 1.0, Color::WHITE.alpha(0.48))),
            ],
            progress_gradient: Some((
                oklch(0.74, 0.13, 158.0),
                oklch(0.84, 0.12, 160.0),
                oklch(0.84, 0.12, 160.0),
            )),
            card_shadow: float_sh,
            card_shadows,
            sidebar_shadows: [
                Some(shadow_outer(5.0, 0.0, ledge)),
                Some(shadow_outer(16.0, 28.0, float_sh)),
                Some(shadow_inset(1.5, 0.0, oklcha(0.92, 0.04, 342.0, 0.26))),
                Some(shadow_inset(-3.0, 6.0, Color::BLACK.alpha(0.32))),
            ],
            nav_active_shadows: [
                Some(shadow_outer(3.0, 0.0, Color::BLACK.alpha(0.44))),
                Some(shadow_inset(1.0, 0.0, oklcha(0.92, 0.04, 342.0, 0.28))),
            ],
            glass_blur: 14.0,
            glass_saturate: 1.45,
            quote_bg: oklcha(0.84, 0.08, 352.0, 0.09),
            quote_bar_bottom: Some(accent),
            checkbox_checked_bg: oklch(0.78, 0.13, 158.0),
            floating_sidebar: true,
            sidebar_inset: 10.0,
            sidebar_radius: 22.0,
            card_radius: 20.0,
            well_radius: 15.0,
            control_radius: 14.0,
            cta_radius: 18.0,
            badge_radius: 999.0,
            checkbox_radius: 7.0,
            continuous_corners: true,
            display_family: Family::Named("SF Pro Rounded, Avenir Next Rounded, sans-serif"),
            ui_family: Family::Named("SF Pro Rounded, -apple-system, sans-serif"),
            guide_line: oklcha(0.86, 0.05, 340.0, 0.22),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.85, 0.11, 356.0)),
                code_bg: oklcha(0.78, 0.09, 346.0, 0.20),
                code_block_bg: oklcha(0.16, 0.042, 326.0, 0.72),
                link: accent,
                quote_bar: accent,
                marker: Some(oklch(0.68, 0.05, 338.0)),
            },
        }
    }

    /// Botanical conservatory Light palette (Prism Greenhouse).
    #[must_use]
    pub fn greenhouse_light() -> Self {
        let fg = oklch(0.28, 0.036, 155.0);
        let accent = oklch(0.51, 0.10, 162.0);
        let cta_top = oklch(0.64, 0.11, 160.0);
        let cta_bot = oklch(0.56, 0.10, 174.0);
        let ambient = oklcha(0.45, 0.055, 156.0, 0.12);
        let ambient_tight = oklcha(0.45, 0.055, 156.0, 0.06);
        let card_shadows = [
            Some(shadow_outer(10.0, 26.0, ambient)),
            Some(shadow_outer(2.0, 5.0, ambient_tight)),
            Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.86))),
            None,
        ];
        Self {
            preset: ThemePreset::Greenhouse,
            is_dark: false,
            bg: oklch(0.972, 0.014, 130.0),
            bg_gradient: Some((
                2.53,
                oklch(0.972, 0.014, 134.0),
                oklch(0.970, 0.016, 92.0),
                oklch(0.968, 0.010, 224.0),
            )),
            backdrop_orbs: [
                Some(BackdropOrb {
                    center: [0.14, 0.12],
                    radius: [480.0, 420.0],
                    color: oklcha(0.90, 0.052, 148.0, 0.76),
                }),
                Some(BackdropOrb {
                    center: [0.88, 0.18],
                    radius: [440.0, 380.0],
                    color: oklcha(0.92, 0.058, 76.0, 0.74),
                }),
                Some(BackdropOrb {
                    center: [0.40, 0.90],
                    radius: [420.0, 360.0],
                    color: oklcha(0.90, 0.048, 358.0, 0.68),
                }),
                None,
            ],
            sidebar_bg: oklcha(0.99, 0.009, 98.0, 0.66),
            surface: oklcha(0.99, 0.009, 98.0, 0.70),
            modal_surface: oklcha(0.99, 0.009, 102.0, 0.94),
            modal_backdrop: oklcha(0.24, 0.036, 155.0, 0.28),
            surface_hover: oklcha(0.94, 0.025, 148.0, 0.72),
            surface_active: oklcha(0.90, 0.048, 148.0, 0.56),
            well: oklcha(0.965, 0.018, 128.0, 0.72),
            border: oklcha(0.82, 0.032, 148.0, 0.52),
            border_strong: oklcha(0.73, 0.045, 150.0, 0.64),
            border_rim_top: Some(Color::WHITE.alpha(0.86)),
            border_rim_bottom: Some(oklcha(0.84, 0.036, 148.0, 0.64)),
            card_border_width: 1.0,
            fg,
            fg_muted: oklch(0.46, 0.034, 152.0),
            fg_subtle: oklch(0.58, 0.030, 152.0),
            accent,
            accent_soft: oklcha(0.64, 0.11, 160.0, 0.16),
            sel: oklcha(0.66, 0.10, 160.0, 0.22),
            pill_bg: oklcha(0.76, 0.08, 156.0, 0.22),
            pill_fg: oklch(0.43, 0.09, 162.0),
            danger: oklch(0.52, 0.15, 22.0),
            danger_soft: oklcha(0.62, 0.13, 22.0, 0.15),
            success: oklch(0.54, 0.11, 152.0),
            warning: oklch(0.60, 0.13, 72.0),
            warning_soft: oklcha(0.84, 0.10, 78.0, 0.24),
            cta_bg: cta_bot,
            cta_bg_hover: oklch(0.52, 0.10, 170.0),
            cta_fg: oklch(0.985, 0.008, 150.0),
            cta_fg_muted: oklcha(0.985, 0.008, 150.0, 0.72),
            cta_gradient: Some((2.356, cta_top, cta_bot)),
            cta_border: Some(Color::WHITE.alpha(0.28)),
            cta_shadows: [
                Some(shadow_outer(6.0, 16.0, oklcha(0.56, 0.10, 172.0, 0.28))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.36))),
                None,
            ],
            progress_gradient: Some((cta_top, oklch(0.77, 0.09, 154.0), oklch(0.80, 0.09, 74.0))),
            card_shadow: ambient,
            card_shadows,
            sidebar_shadows: [
                Some(shadow_outer(10.0, 26.0, ambient)),
                Some(shadow_outer(2.0, 6.0, ambient_tight)),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.86))),
                None,
            ],
            nav_active_shadows: [Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.78))), None],
            glass_blur: 18.0,
            glass_saturate: 1.35,
            quote_bg: oklcha(0.94, 0.028, 145.0, 0.56),
            quote_bar_bottom: None,
            checkbox_checked_bg: cta_top,
            floating_sidebar: true,
            sidebar_inset: 8.0,
            sidebar_radius: 16.0,
            card_radius: 15.0,
            well_radius: 10.0,
            control_radius: 9.0,
            cta_radius: 11.0,
            badge_radius: 8.0,
            checkbox_radius: 6.0,
            continuous_corners: true,
            display_family: Family::Named("New York, Georgia, serif"),
            ui_family: Family::Sans,
            guide_line: oklcha(0.78, 0.032, 148.0, 0.52),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.42, 0.09, 162.0)),
                code_bg: oklcha(0.78, 0.05, 148.0, 0.18),
                code_block_bg: oklcha(0.945, 0.018, 136.0, 0.74),
                link: accent,
                quote_bar: cta_top,
                marker: Some(oklch(0.58, 0.03, 152.0)),
            },
        }
    }

    /// Deep moss conservatory Dark palette (Prism Greenhouse).
    #[must_use]
    pub fn greenhouse_dark() -> Self {
        let fg = oklch(0.94, 0.020, 148.0);
        let accent = oklch(0.80, 0.10, 158.0);
        let cta_top = oklch(0.76, 0.11, 158.0);
        let cta_bot = oklch(0.66, 0.10, 170.0);
        let ambient = Color::BLACK.alpha(0.38);
        Self {
            preset: ThemePreset::Greenhouse,
            is_dark: true,
            bg: oklch(0.20, 0.022, 162.0),
            bg_gradient: Some((
                2.53,
                oklch(0.20, 0.022, 162.0),
                oklch(0.21, 0.018, 154.0),
                oklch(0.20, 0.016, 224.0),
            )),
            backdrop_orbs: [
                Some(BackdropOrb {
                    center: [0.14, 0.12],
                    radius: [480.0, 420.0],
                    color: oklcha(0.34, 0.062, 156.0, 0.70),
                }),
                Some(BackdropOrb {
                    center: [0.88, 0.18],
                    radius: [420.0, 360.0],
                    color: oklcha(0.32, 0.048, 68.0, 0.54),
                }),
                Some(BackdropOrb {
                    center: [0.40, 0.90],
                    radius: [420.0, 360.0],
                    color: oklcha(0.29, 0.052, 294.0, 0.54),
                }),
                None,
            ],
            sidebar_bg: oklcha(0.25, 0.026, 158.0, 0.62),
            surface: oklcha(0.26, 0.028, 158.0, 0.62),
            modal_surface: oklcha(0.24, 0.026, 158.0, 0.94),
            modal_backdrop: Color::BLACK.alpha(0.48),
            surface_hover: oklcha(0.75, 0.08, 158.0, 0.14),
            surface_active: oklcha(0.75, 0.10, 158.0, 0.19),
            well: oklcha(0.18, 0.022, 160.0, 0.58),
            border: oklcha(0.90, 0.04, 150.0, 0.15),
            border_strong: oklcha(0.90, 0.05, 150.0, 0.24),
            border_rim_top: Some(oklcha(0.92, 0.04, 150.0, 0.20)),
            border_rim_bottom: Some(oklcha(0.86, 0.04, 150.0, 0.10)),
            card_border_width: 1.0,
            fg,
            fg_muted: oklch(0.77, 0.036, 148.0),
            fg_subtle: oklch(0.62, 0.036, 148.0),
            accent,
            accent_soft: oklcha(0.80, 0.10, 158.0, 0.19),
            sel: oklcha(0.76, 0.11, 158.0, 0.28),
            pill_bg: oklcha(0.76, 0.09, 158.0, 0.22),
            pill_fg: oklch(0.88, 0.06, 154.0),
            danger: oklch(0.72, 0.15, 22.0),
            danger_soft: oklcha(0.64, 0.14, 22.0, 0.20),
            success: oklch(0.80, 0.11, 152.0),
            warning: oklch(0.82, 0.11, 76.0),
            warning_soft: oklcha(0.70, 0.11, 76.0, 0.20),
            cta_bg: cta_top,
            cta_bg_hover: oklch(0.72, 0.11, 162.0),
            cta_fg: oklch(0.18, 0.032, 158.0),
            cta_fg_muted: oklcha(0.18, 0.032, 158.0, 0.65),
            cta_gradient: Some((2.356, cta_top, cta_bot)),
            cta_border: Some(oklcha(0.95, 0.03, 150.0, 0.26)),
            cta_shadows: [
                Some(shadow_outer(6.0, 18.0, oklcha(0.66, 0.12, 162.0, 0.28))),
                Some(shadow_inset(1.0, 0.0, Color::WHITE.alpha(0.38))),
                None,
            ],
            progress_gradient: Some((cta_top, oklch(0.85, 0.09, 148.0), oklch(0.84, 0.09, 78.0))),
            card_shadow: ambient,
            card_shadows: [
                Some(shadow_outer(10.0, 26.0, ambient)),
                Some(shadow_inset(1.0, 0.0, oklcha(0.92, 0.04, 150.0, 0.16))),
                None,
                None,
            ],
            sidebar_shadows: [
                Some(shadow_outer(12.0, 30.0, Color::BLACK.alpha(0.42))),
                Some(shadow_inset(1.0, 0.0, oklcha(0.92, 0.04, 150.0, 0.18))),
                None,
                None,
            ],
            nav_active_shadows: [
                Some(shadow_inset(1.0, 0.0, oklcha(0.92, 0.04, 150.0, 0.18))),
                None,
            ],
            glass_blur: 18.0,
            glass_saturate: 1.35,
            quote_bg: oklcha(0.76, 0.09, 158.0, 0.09),
            quote_bar_bottom: None,
            checkbox_checked_bg: cta_top,
            floating_sidebar: true,
            sidebar_inset: 8.0,
            sidebar_radius: 16.0,
            card_radius: 15.0,
            well_radius: 10.0,
            control_radius: 9.0,
            cta_radius: 11.0,
            badge_radius: 8.0,
            checkbox_radius: 6.0,
            continuous_corners: true,
            display_family: Family::Named("New York, Georgia, serif"),
            ui_family: Family::Sans,
            guide_line: oklcha(0.86, 0.04, 150.0, 0.18),
            rich_style: RichStyle {
                code_fg: Some(oklch(0.86, 0.08, 154.0)),
                code_bg: oklcha(0.74, 0.06, 156.0, 0.18),
                code_block_bg: oklcha(0.16, 0.022, 160.0, 0.68),
                link: accent,
                quote_bar: cta_top,
                marker: Some(oklch(0.66, 0.04, 148.0)),
            },
        }
    }

    /// Returns `(top, bottom)` swatch colors representing a preset dot in pickers.
    #[must_use]
    pub fn preset_swatch(preset: ThemePreset, is_dark: bool) -> (Color, Color) {
        match (preset, is_dark) {
            (ThemePreset::Atelier, false) => (oklch(0.96, 0.010, 82.0), oklch(0.24, 0.012, 70.0)),
            (ThemePreset::Atelier, true) => (oklch(0.82, 0.010, 250.0), oklch(0.22, 0.008, 255.0)),
            (ThemePreset::Sunshower, _) => (oklch(0.84, 0.10, 230.0), oklch(0.70, 0.15, 296.0)),
            (ThemePreset::Cloudberry, _) => (oklch(0.82, 0.13, 12.0), oklch(0.74, 0.13, 158.0)),
            (ThemePreset::Greenhouse, _) => (oklch(0.84, 0.08, 146.0), oklch(0.58, 0.10, 168.0)),
        }
    }

    /// Display font style (wordmark, greeting, page title, H1/H2).
    #[must_use]
    pub fn display_font(&self, size: f32, weight: f32) -> TextStyle {
        TextStyle::new(size, weight).family(self.display_family)
    }

    /// Standard UI font style matching the active preset.
    #[must_use]
    pub fn ui_font(&self, size: f32, weight: f32) -> TextStyle {
        TextStyle::new(size, weight).family(self.ui_family)
    }

    /// Prose body font family: explicit serif or the active theme's UI family.
    #[must_use]
    pub fn prose_family(&self, font: ProseFont) -> Family {
        match font {
            ProseFont::Serif => SERIF_PROSE_FAMILY,
            ProseFont::Sans => self.ui_family,
        }
    }

    fn prose_display_family(&self, font: ProseFont) -> Family {
        match font {
            ProseFont::Serif => SERIF_PROSE_FAMILY,
            ProseFont::Sans => self.display_family,
        }
    }

    /// Builds the editorial prose typography scale for the selected font and size.
    #[must_use]
    pub fn prose_typography(&self, font: ProseFont, size: ProseSize) -> ProseTypography {
        let scale = size.scale();
        let measure_max_w = match size {
            ProseSize::Compact => 650.0,
            ProseSize::Comfortable => 680.0,
            ProseSize::Large => 720.0,
        };
        let prose_family = self.prose_family(font);
        let display_family = self.prose_display_family(font);
        ProseTypography {
            measure_max_w,
            page_title: TextStyle::new(32.0 * scale, 700.0)
                .family(display_family)
                .lh((39.0 * scale).round())
                .tracking(-0.5),
            h1: TextStyle::new(24.0 * scale, 700.0)
                .family(display_family)
                .lh((31.0 * scale).round())
                .tracking(-0.35),
            h2: TextStyle::new(20.0 * scale, 650.0)
                .family(display_family)
                .lh((27.0 * scale).round())
                .tracking(-0.2),
            h3: TextStyle::new(17.0 * scale, 620.0)
                .family(prose_family)
                .lh((24.0 * scale).round())
                .tracking(-0.1),
            h4_plus: TextStyle::new(15.5 * scale, 620.0)
                .family(prose_family)
                .lh((22.0 * scale).round()),
            body: TextStyle::new(16.0 * scale, 400.0)
                .family(prose_family)
                .lh((27.0 * scale).round()),
            list_item: TextStyle::new(15.75 * scale, 400.0)
                .family(prose_family)
                .lh((26.0 * scale).round()),
            quote: TextStyle::new(15.5 * scale, 400.0)
                .family(prose_family)
                .lh((26.0 * scale).round())
                .italic(),
            callout: TextStyle::new(15.0 * scale, 420.0)
                .family(prose_family)
                .lh((24.0 * scale).round()),
            code: TextStyle::new(13.5 * scale, 400.0)
                .family(Family::Mono)
                .lh((21.5 * scale).round()),
            list_marker: TextStyle::new(14.5 * scale, 500.0)
                .family(Family::Sans)
                .lh((26.0 * scale).round()),
        }
    }

    /// Full-window atmospheric gradient + pastel orb layer placed behind floating glass panes.
    #[must_use]
    pub fn backdrop_layer(&self) -> Option<El> {
        let has_orbs = self.backdrop_orbs.iter().any(Option::is_some);
        if self.bg_gradient.is_none() && !has_orbs {
            return None;
        }
        let mut layer = el()
            .key("theme-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(self.bg);
        if let Some((angle, c0, c1, c2)) = self.bg_gradient {
            layer = layer.linear_gradient(angle, [(0.0, c0), (0.5, c1), (1.0, c2)]);
        }
        for orb in self.backdrop_orbs.into_iter().flatten() {
            let mid = orb.color.alpha(orb.color.a * 0.35);
            let edge = orb.color.alpha(0.0);
            layer = layer.child(
                el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .radial_gradient(
                        orb.center,
                        orb.radius,
                        [(0.0, orb.color), (0.65, mid), (1.0, edge)],
                    ),
            );
        }
        Some(layer)
    }

    /// Applies glass, corner curve, rim border, and shadows to a sidebar or side panel.
    #[must_use]
    pub fn style_sidebar(&self, mut node: El) -> El {
        node = node.fill(self.sidebar_bg);
        if self.sidebar_radius > 0.0 {
            node = node.radius(self.sidebar_radius);
        }
        if self.continuous_corners && self.sidebar_radius > 0.0 {
            node = node.continuous_corners();
        }
        if self.glass_blur > 0.0 {
            node = node
                .backdrop_blur(BackdropBlur::new(self.glass_blur).saturate(self.glass_saturate));
        }
        if self.floating_sidebar {
            node = self.apply_surface_border(node);
        }
        for s in self.sidebar_shadows.into_iter().flatten() {
            node = node.box_shadow(s);
        }
        node
    }

    /// Applies frosted glass, rim border, corner curve, and shadows to a content card.
    #[must_use]
    pub fn style_card(&self, mut node: El) -> El {
        node = node.radius(self.card_radius).fill(self.surface);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        if self.glass_blur > 0.0 {
            node = node
                .backdrop_blur(BackdropBlur::new(self.glass_blur).saturate(self.glass_saturate));
        }
        node = self.apply_surface_border(node);
        for s in self.card_shadows.into_iter().flatten() {
            node = node.box_shadow(s);
        }
        node
    }

    /// Applies higher-opacity glass, strong border, corner curve, and shadows to modals and popovers.
    #[must_use]
    pub fn style_modal(&self, mut node: El) -> El {
        node = node.radius(self.card_radius).fill(self.modal_surface);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        if self.glass_blur > 0.0 {
            node = node
                .backdrop_blur(BackdropBlur::new(self.glass_blur).saturate(self.glass_saturate));
        }
        node = if let (Some(top), Some(bot)) = (self.border_rim_top, self.border_rim_bottom) {
            node.border_gradient(self.card_border_width, top, bot)
        } else {
            node.border(self.card_border_width, self.border_strong)
        };
        for s in self.card_shadows.into_iter().flatten() {
            node = node.box_shadow(s);
        }
        node
    }

    /// Applies gradient fill, rim border, corner curve, and glossy/glow shadows to primary CTAs.
    #[must_use]
    pub fn style_cta(&self, mut node: El) -> El {
        node = node
            .radius(self.cta_radius)
            .fill(self.cta_bg)
            .hover(self.cta_bg_hover);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        if let Some((angle, c0, c1)) = self.cta_gradient {
            node = node.linear_gradient(angle, [(0.0, c0), (1.0, c1)]);
        }
        if let Some(border) = self.cta_border {
            node = node.border(1.0, border);
        }
        for s in self.cta_shadows.into_iter().flatten() {
            node = node.box_shadow(s);
        }
        node
    }

    /// Applies recessed well fill, subtle border, and corner curve to inputs and sub-tiles.
    #[must_use]
    pub fn style_well(&self, mut node: El) -> El {
        node = node
            .radius(self.well_radius)
            .fill(self.well)
            .border(1.0, self.border);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        node
    }

    /// Applies preset corner radius and curve to buttons, chips, and tabs.
    #[must_use]
    pub fn style_control(&self, mut node: El) -> El {
        node = node.radius(self.control_radius);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        node
    }

    /// Applies preset radius, fill, hover, and active sheen shadow to navigation rows.
    #[must_use]
    pub fn style_nav_item(&self, mut node: El, active: bool) -> El {
        node = node
            .radius(self.control_radius)
            .fill(if active {
                self.surface_active
            } else {
                Color::TRANSPARENT
            })
            .hover(if active {
                self.surface_active
            } else {
                self.surface_hover
            });
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        if active {
            for s in self.nav_active_shadows.into_iter().flatten() {
                node = node.box_shadow(s);
            }
        }
        node
    }

    /// Styles the outer recessed track of a segmented control (`Note | Todo`).
    #[must_use]
    pub fn style_segmented_track(&self, mut node: El) -> El {
        node = node
            .padding(2.5)
            .gap(2.0)
            .radius(self.well_radius)
            .fill(self.well)
            .border(1.0, self.border);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        node
    }

    /// Styles a segment button concentrically nested inside [`Self::style_segmented_track`].
    #[must_use]
    pub fn style_segmented_item(&self, mut node: El, active: bool) -> El {
        let inner_r = (self.well_radius - 2.5).max(5.0);
        node = node.radius(inner_r);
        if self.continuous_corners {
            node = node.continuous_corners();
        }
        if active {
            let active_fill = if self.floating_sidebar {
                self.surface_active
            } else {
                self.surface
            };
            node = node.fill(active_fill).hover(active_fill);
            if self.floating_sidebar {
                for s in self.nav_active_shadows.into_iter().flatten() {
                    node = node.box_shadow(s);
                }
            } else {
                node = node.border(1.0, self.border).box_shadow(shadow_outer(
                    1.0,
                    2.0,
                    self.card_shadow,
                ));
            }
        } else {
            node = node.fill(Color::TRANSPARENT).hover(self.surface_hover);
        }
        node
    }

    fn apply_surface_border(&self, node: El) -> El {
        if let (Some(top), Some(bot)) = (self.border_rim_top, self.border_rim_bottom) {
            node.border_gradient(self.card_border_width, top, bot)
        } else {
            node.border(self.card_border_width, self.border)
        }
    }

    /// Returns `(foreground, soft_background)` OKLCH colors for a folder color swatch slug.
    #[must_use]
    pub fn folder_color(&self, slug: Option<&str>) -> (Color, Color) {
        let key = slug.unwrap_or("default");
        let bg_alpha = if self.floating_sidebar { 0.22 } else { 0.13 };
        if self.is_dark {
            let dark_alpha = if self.floating_sidebar { 0.24 } else { 0.18 };
            match key {
                "blue" => (
                    oklch(0.76, 0.13, 245.0),
                    oklcha(0.72, 0.13, 245.0, dark_alpha),
                ),
                "teal" => (
                    oklch(0.78, 0.11, 185.0),
                    oklcha(0.74, 0.11, 185.0, dark_alpha),
                ),
                "green" => (
                    oklch(0.78, 0.13, 145.0),
                    oklcha(0.74, 0.13, 145.0, dark_alpha),
                ),
                "amber" => (
                    oklch(0.82, 0.13, 75.0),
                    oklcha(0.78, 0.13, 75.0, dark_alpha),
                ),
                "coral" => (
                    oklch(0.76, 0.14, 32.0),
                    oklcha(0.72, 0.14, 32.0, dark_alpha),
                ),
                "violet" => (
                    oklch(0.76, 0.13, 295.0),
                    oklcha(0.72, 0.13, 295.0, dark_alpha),
                ),
                "rose" => (
                    oklch(0.77, 0.14, 355.0),
                    oklcha(0.73, 0.14, 355.0, dark_alpha),
                ),
                _ => (self.fg_muted, self.well),
            }
        } else {
            match key {
                "blue" => (
                    oklch(0.49, 0.14, 245.0),
                    oklcha(0.54, 0.14, 245.0, bg_alpha),
                ),
                "teal" => (
                    oklch(0.48, 0.11, 185.0),
                    oklcha(0.52, 0.11, 185.0, bg_alpha),
                ),
                "green" => (
                    oklch(0.47, 0.14, 145.0),
                    oklcha(0.52, 0.14, 145.0, bg_alpha),
                ),
                "amber" => (
                    oklch(0.56, 0.15, 70.0),
                    oklcha(0.66, 0.15, 75.0, bg_alpha + 0.03),
                ),
                "coral" => (oklch(0.53, 0.16, 30.0), oklcha(0.58, 0.16, 32.0, bg_alpha)),
                "violet" => (
                    oklch(0.50, 0.15, 295.0),
                    oklcha(0.55, 0.15, 295.0, bg_alpha),
                ),
                "rose" => (
                    oklch(0.52, 0.16, 355.0),
                    oklcha(0.56, 0.16, 355.0, bg_alpha),
                ),
                _ => (self.fg_muted, self.well),
            }
        }
    }
}

impl ThemePalette {
    fn spreadsheet_hue(color: NamedColor) -> (f32, f32, f32) {
        match color {
            NamedColor::Rose => (18.0, 0.055, 0.91),
            NamedColor::Amber => (85.0, 0.075, 0.92),
            NamedColor::Green => (150.0, 0.06, 0.91),
            NamedColor::Blue => (245.0, 0.05, 0.91),
            NamedColor::Violet => (300.0, 0.05, 0.91),
            NamedColor::Grey => (260.0, 0.012, 0.91),
        }
    }

    fn spreadsheet_theme_adjust(&self) -> (f32, f32, f32) {
        match self.preset {
            ThemePreset::Atelier => (0.0, 0.0, 1.0),
            ThemePreset::Sunshower => (5.0, 0.02, 1.12),
            ThemePreset::Cloudberry => (-6.0, -0.01, 1.02),
            ThemePreset::Greenhouse => (-10.0, 0.0, 0.92),
        }
    }

    /// Theme-chosen named fill colour for a Spreadsheet cell.
    #[must_use]
    pub fn spreadsheet_fill(&self, color: NamedColor) -> Color {
        let (hue, chroma, light_l) = Self::spreadsheet_hue(color);
        let (hue_shift, light_shift, chroma_scale) = self.spreadsheet_theme_adjust();
        if self.is_dark {
            oklch(
                (0.34 + light_shift * 0.5).clamp(0.22, 0.46),
                chroma * chroma_scale * 1.05,
                hue + hue_shift,
            )
        } else {
            oklch(
                (light_l + light_shift).clamp(0.82, 0.96),
                chroma * chroma_scale,
                hue + hue_shift,
            )
        }
    }

    /// Theme-chosen named text colour readable on Spreadsheet cell backgrounds.
    #[must_use]
    pub fn spreadsheet_text(&self, color: NamedColor) -> Color {
        let (hue, chroma, _) = Self::spreadsheet_hue(color);
        let (hue_shift, _, chroma_scale) = self.spreadsheet_theme_adjust();
        if self.is_dark {
            oklch(0.80, chroma * chroma_scale * 0.85, hue + hue_shift)
        } else {
            oklch(0.46, chroma * chroma_scale, hue + hue_shift)
        }
    }

    /// Theme-aware soft fill for a conditional formatting tone.
    #[must_use]
    pub fn conditional_fill(&self, tone: CondFormatTone) -> Color {
        match tone {
            CondFormatTone::Accent => self.accent_soft,
            CondFormatTone::Green => self.spreadsheet_fill(NamedColor::Green),
            CondFormatTone::Amber => self.spreadsheet_fill(NamedColor::Amber),
            CondFormatTone::Red => self.spreadsheet_fill(NamedColor::Rose),
            CondFormatTone::Blue => self.spreadsheet_fill(NamedColor::Blue),
            CondFormatTone::Violet => self.spreadsheet_fill(NamedColor::Violet),
        }
    }

    /// Theme-aware readable text colour for a conditional formatting tone.
    #[must_use]
    pub fn conditional_text(&self, tone: CondFormatTone) -> Color {
        match tone {
            CondFormatTone::Accent => self.accent,
            CondFormatTone::Green => self.spreadsheet_text(NamedColor::Green),
            CondFormatTone::Amber => self.spreadsheet_text(NamedColor::Amber),
            CondFormatTone::Red => self.spreadsheet_text(NamedColor::Rose),
            CondFormatTone::Blue => self.spreadsheet_text(NamedColor::Blue),
            CondFormatTone::Violet => self.spreadsheet_text(NamedColor::Violet),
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

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Color;

    fn luminance(color: Color) -> f32 {
        0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn named_spreadsheet_colors_are_readable_in_every_theme() {
        let presets = [
            ThemePreset::Atelier,
            ThemePreset::Sunshower,
            ThemePreset::Cloudberry,
            ThemePreset::Greenhouse,
        ];
        let colors = [
            NamedColor::Rose,
            NamedColor::Amber,
            NamedColor::Green,
            NamedColor::Blue,
            NamedColor::Violet,
            NamedColor::Grey,
        ];
        for preset in presets {
            for dark in [false, true] {
                let palette = ThemePalette::for_theme(
                    preset,
                    if dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    false,
                );
                for color in colors {
                    let fill = palette.spreadsheet_fill(color);
                    assert_eq!(fill.a, 1.0);
                    let ratio = contrast(palette.fg, fill);
                    assert!(
                        ratio >= 4.5,
                        "{preset:?} dark={dark} {color:?} fill text contrast {ratio:.2}"
                    );
                    let named_text = palette.spreadsheet_text(color);
                    let surface_ratio = contrast(named_text, palette.surface);
                    assert!(
                        surface_ratio >= 4.5,
                        "{preset:?} dark={dark} {color:?} text contrast {surface_ratio:.2}"
                    );
                    for other in colors {
                        let cross = contrast(named_text, palette.spreadsheet_fill(other));
                        assert!(
                            cross >= 4.5,
                            "{preset:?} dark={dark} {color:?} on {other:?} contrast {cross:.2}"
                        );
                    }
                }
            }
        }
        // Named colours must be chosen per theme rather than fixed values.
        let atelier = ThemePalette::atelier_light().spreadsheet_fill(NamedColor::Blue);
        let cloudberry = ThemePalette::cloudberry_light().spreadsheet_fill(NamedColor::Blue);
        assert_ne!(atelier, cloudberry);
        let dark = ThemePalette::atelier_dark().spreadsheet_fill(NamedColor::Blue);
        assert_ne!(atelier, dark);
    }

    #[test]
    fn prose_typography_has_editorial_line_heights_scale_and_serif_family() {
        let palette = ThemePalette::atelier_light();
        let comfortable = palette.prose_typography(ProseFont::Sans, ProseSize::Comfortable);
        assert!(comfortable.body.line_height >= comfortable.body.size * 1.6);
        assert!(comfortable.list_item.line_height >= comfortable.list_item.size * 1.55);
        assert!(comfortable.quote.line_height >= comfortable.quote.size * 1.6);
        assert!(comfortable.quote.italic);
        assert!(comfortable.h1.size > comfortable.h2.size);
        assert!(comfortable.h2.size > comfortable.h3.size);
        assert!(comfortable.h3.size > comfortable.body.size);
        assert!(comfortable.page_title.size > comfortable.h1.size);
        assert_eq!(comfortable.measure_max_w, 680.0);
        assert_eq!(comfortable.body.family, palette.ui_family);
        assert_eq!(comfortable.h1.family, palette.display_family);
        assert_eq!(comfortable.code.family, Family::Mono);
        assert!(comfortable.body.tracking == 0.0);
        assert!(comfortable.h1.tracking < 0.0);

        let compact = palette.prose_typography(ProseFont::Sans, ProseSize::Compact);
        let large = palette.prose_typography(ProseFont::Sans, ProseSize::Large);
        assert!(compact.body.size < comfortable.body.size);
        assert!(comfortable.body.size < large.body.size);
        assert!(compact.body.line_height < comfortable.body.line_height);
        assert!(comfortable.body.line_height < large.body.line_height);
        assert!(compact.measure_max_w < comfortable.measure_max_w);
        assert!(comfortable.measure_max_w < large.measure_max_w);

        let serif = palette.prose_typography(ProseFont::Serif, ProseSize::Comfortable);
        assert_eq!(serif.body.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.list_item.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.quote.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.page_title.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.h1.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.h2.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.h3.family, SERIF_PROSE_FAMILY);
        assert_eq!(serif.code.family, Family::Mono);
        assert_eq!(serif.list_marker.family, Family::Sans);

        for &preset in ThemePreset::ALL {
            for dark in [false, true] {
                let p = ThemePalette::for_theme(
                    preset,
                    if dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    false,
                );
                for &size in ProseSize::ALL {
                    for &font in ProseFont::ALL {
                        let t = p.prose_typography(font, size);
                        assert!(t.body.line_height > 0.0);
                        assert!(t.body.line_height >= t.body.size * 1.6);
                        assert!(
                            t.h1.size > t.h2.size
                                && t.h2.size > t.h3.size
                                && t.h3.size > t.body.size
                        );
                        if font == ProseFont::Serif {
                            assert_eq!(t.body.family, SERIF_PROSE_FAMILY);
                        }
                    }
                }
            }
        }
    }
}
