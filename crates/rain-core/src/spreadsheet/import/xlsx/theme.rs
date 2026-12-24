use super::super::xml::XmlNode;

#[derive(Clone, Debug)]
pub(crate) struct ThemeColors {
    /// Indexed like OOXML theme attributes: 0=lt1, 1=dk1, 2=lt2, 3=dk2,
    /// 4..=9=accent1..accent6, 10=hlink, 11=folHlink.
    slots: [(u8, u8, u8); 12],
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self {
            slots: [
                (0xFF, 0xFF, 0xFF),
                (0x00, 0x00, 0x00),
                (0xE7, 0xE6, 0xE6),
                (0x44, 0x54, 0x6A),
                (0x44, 0x72, 0xC4),
                (0xED, 0x7D, 0x31),
                (0xA5, 0xA5, 0xA5),
                (0xFF, 0xC0, 0x00),
                (0x5B, 0x9B, 0xD5),
                (0x70, 0xAD, 0x47),
                (0x05, 0x63, 0xC1),
                (0x95, 0x4F, 0x72),
            ],
        }
    }
}

impl ThemeColors {
    pub(crate) fn parse(root: &XmlNode) -> Self {
        let mut colors = Self::default();
        let Some(scheme) = root
            .descendants()
            .find(|node| node.tag_name() == "clrScheme")
        else {
            return colors;
        };
        let mut lookup = std::collections::HashMap::new();
        for slot in scheme.children() {
            if let Some(rgb) = read_scheme_color(slot) {
                lookup.insert(slot.tag_name().to_owned(), rgb);
            }
        }
        let order = [
            "lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5",
            "accent6", "hlink", "folHlink",
        ];
        for (index, name) in order.iter().enumerate() {
            if let Some(rgb) = lookup.get(*name) {
                colors.slots[index] = *rgb;
            }
        }
        colors
    }

    pub(crate) fn resolve(&self, index: i32, tint: f64) -> Option<(u8, u8, u8)> {
        let slot = usize::try_from(index).ok()?;
        let base = *self.slots.get(slot)?;
        if tint == 0.0 || !tint.is_finite() {
            return Some(base);
        }
        Some(apply_tint(base, tint))
    }
}

fn read_scheme_color(node: &XmlNode) -> Option<(u8, u8, u8)> {
    for child in node.children() {
        match child.tag_name() {
            "srgbClr" => return parse_hex(child.attr("val")?),
            "sysClr" => {
                let value = child.attr("lastClr").or_else(|| child.attr("val"))?;
                return parse_hex(value);
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn parse_hex(raw: &str) -> Option<(u8, u8, u8)> {
    let raw = raw.trim().trim_start_matches('#');
    let hex = match raw.len() {
        6 => raw,
        8 => &raw[2..],
        _ => return None,
    };
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

pub(crate) fn format_hex(rgb: (u8, u8, u8)) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb.0, rgb.1, rgb.2)
}

fn rgb_to_hls(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let r = f64::from(r) / 255.0;
    let g = f64::from(g) / 255.0;
    let b = f64::from(b) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f64::EPSILON {
        return (0.0, l, 0.0);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h, l, s)
}

fn hue_to_rgb(p: f64, q: f64, mut t: f64) -> f64 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 1.0 / 2.0 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

fn hls_to_rgb(h: f64, l: f64, s: f64) -> (u8, u8, u8) {
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        (
            hue_to_rgb(p, q, h + 1.0 / 3.0),
            hue_to_rgb(p, q, h),
            hue_to_rgb(p, q, h - 1.0 / 3.0),
        )
    };
    let to = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    (to(r), to(g), to(b))
}

pub(crate) fn apply_tint(rgb: (u8, u8, u8), tint: f64) -> (u8, u8, u8) {
    let (h, l, s) = rgb_to_hls(rgb.0, rgb.1, rgb.2);
    let tint = tint.clamp(-1.0, 1.0);
    let l = if tint < 0.0 {
        l * (1.0 + tint)
    } else {
        l * (1.0 - tint) + tint
    };
    hls_to_rgb(h, l.clamp(0.0, 1.0), s)
}

/// Maps an imported RGB colour to Rain's nearest named colour.
pub(crate) fn nearest_named_color(rgb: (u8, u8, u8)) -> super::super::super::NamedColor {
    use super::super::super::NamedColor;
    let (h, l, s) = rgb_to_hls(rgb.0, rgb.1, rgb.2);
    // Low-saturation and near-black/white colours read as grey.
    if s < 0.10 || l < 0.08 || l > 0.96 {
        return NamedColor::Grey;
    }
    let degrees = h * 360.0;
    if !(20.0..70.0).contains(&degrees)
        && !(70.0..170.0).contains(&degrees)
        && !(170.0..255.0).contains(&degrees)
        && !(255.0..330.0).contains(&degrees)
    {
        return NamedColor::Rose;
    }
    if (20.0..70.0).contains(&degrees) {
        NamedColor::Amber
    } else if (70.0..170.0).contains(&degrees) {
        NamedColor::Green
    } else if (170.0..255.0).contains(&degrees) {
        NamedColor::Blue
    } else if (255.0..330.0).contains(&degrees) {
        NamedColor::Violet
    } else {
        NamedColor::Rose
    }
}

/// Near-black text is Excel's normal/automatic text colour: all channels at or below 0x20.
pub(crate) fn is_automatic_text_color(rgb: (u8, u8, u8)) -> bool {
    rgb.0 <= 0x20 && rgb.1 <= 0x20 && rgb.2 <= 0x20
}

/// Near-white fill is no fill: every channel at or above 0xF8.
///
/// Excel's lightest grey, F2F2F2, stays below this because people use it to shade headers.
pub(crate) fn is_no_fill_color(rgb: (u8, u8, u8)) -> bool {
    rgb.0 >= 0xF8 && rgb.1 >= 0xF8 && rgb.2 >= 0xF8
}

#[cfg(test)]
mod tests {
    use super::{is_no_fill_color, nearest_named_color};
    use crate::spreadsheet::NamedColor;

    #[test]
    fn excels_lightest_grey_shading_is_kept_as_grey_and_white_is_no_fill() {
        assert!(is_no_fill_color((0xFF, 0xFF, 0xFF)));
        assert!(!is_no_fill_color((0xF2, 0xF2, 0xF2)));
        assert_eq!(nearest_named_color((0xF2, 0xF2, 0xF2)), NamedColor::Grey);
    }
}
