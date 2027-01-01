//! Colours. The panel colour follows the desktop's current theme; the accent
//! is the theme accent's complement (opposite hue), so the explorer goes with
//! the desktop but stands apart from it. Both are then adjusted so everything
//! stays high contrast over whatever is behind.

use std::path::PathBuf;

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Bubbles, buttons, highlights.
    pub accent: Rgb,
    /// Lines and secondary text in the accent hue.
    pub accent_light: Rgb,
    /// Text and marks drawn on top of the accent.
    pub on_accent: Rgb,
    /// Cards, dock and popups.
    pub bg: Rgb,
    /// Folder bubbles by depth: main folders bright, each level below darker and quieter.
    pub levels: [Rgb; 3],
}

const DEFAULT_ACCENT: Rgb = (255, 46, 136);

fn parse_hex(s: &str) -> Option<Rgb> {
    let h = s.trim().trim_matches('"').trim_start_matches('#').trim_start_matches("0x");
    // Hyprland prints aarrggbb; themes use rrggbb.
    let h = if h.len() == 8 { &h[2..] } else { h };
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn lum(c: Rgb) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// `key = "#rrggbb"` lines from a theme's colors.toml.
fn toml_color(text: &str, key: &str) -> Option<Rgb> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| parse_hex(v)).flatten()
    })
}

fn theme_file() -> Option<String> {
    let home = crate::places::home();
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/state"));
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    [state.join("omarchy/current/theme/colors.toml"), config.join("omarchy/current/theme/colors.toml")]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
}

fn hyprland_accent() -> Option<Rgb> {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let out = std::process::Command::new("hyprctl").args(["getoption", "general:col.active_border"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace().find_map(|w| if w.len() == 8 { parse_hex(w) } else { None })
}

/// The opposite hue, kept vivid and mid-bright.
fn complement(c: Rgb) -> Rgb {
    let (r, g, b) = (c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let l = (max + min) / 2.0;
    let sat = if d < 1e-4 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) };
    let hue = if d < 1e-4 {
        // A grey theme has no opposite; use a clear blue.
        30.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let (h, s, l) = ((hue + 180.0).rem_euclid(360.0), sat.max(0.8), 0.6f32);
    let c2 = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c2 * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c2 / 2.0;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c2, x, 0.0),
        1 => (x, c2, 0.0),
        2 => (0.0, c2, x),
        3 => (0.0, x, c2),
        4 => (x, 0.0, c2),
        _ => (c2, 0.0, x),
    };
    let f = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (f(r), f(g), f(b))
}

impl Theme {
    pub fn level(&self, depth: usize) -> Rgb {
        self.levels[depth.clamp(1, 3) - 1]
    }

    /// Dark or white, whichever reads better on `c`.
    pub fn on(c: Rgb) -> Rgb {
        let dark = (12, 10, 10);
        if contrast(dark, c) >= contrast((255, 255, 255), c) { dark } else { (255, 255, 255) }
    }

    pub fn load(accent_override: Option<&str>) -> Theme {
        let file = theme_file();
        // An explicit --accent is used as given; a theme colour is flipped to
        // its complement so the explorer is easy to tell from the desktop.
        let accent = accent_override.and_then(parse_hex).unwrap_or_else(|| {
            file.as_deref()
                .and_then(|t| toml_color(t, "accent"))
                .or_else(hyprland_accent)
                .map(complement)
                .unwrap_or(DEFAULT_ACCENT)
        });
        let bg = file.as_deref().and_then(|t| toml_color(t, "background")).unwrap_or((14, 14, 20));
        Theme::from(accent, bg)
    }

    pub fn from(mut accent: Rgb, mut bg: Rgb) -> Theme {
        // Panels are always near-black so white text on them is maximal contrast.
        while lum(bg) > 0.012 {
            bg = mix(bg, (0, 0, 0), 0.25);
        }
        // A dim or grey accent would vanish; lift it until it stands out.
        let mut guard = 0;
        while contrast(accent, bg) < 5.5 && guard < 20 {
            accent = mix(accent, (255, 255, 255), 0.12);
            guard += 1;
        }
        let accent_light = mix(accent, (255, 255, 255), 0.42);
        let dark = (12, 10, 10);
        let on_accent = if contrast(dark, accent) >= contrast((255, 255, 255), accent) { dark } else { (255, 255, 255) };
        let levels = [mix(accent, (255, 255, 255), 0.06), mix(accent, bg, 0.62), mix(accent, bg, 0.78)];
        Theme { accent, accent_light, on_accent, bg, levels }
    }
}
