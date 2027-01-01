//! Font discovery (fontdb) and text rasterization (ttf-parser outlines filled
//! with tiny-skia). Labels get a dark halo so they read on any wallpaper or
//! window underneath the transparent overlay.

use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Style {
    Regular,
    Bold,
    Mono,
}

pub struct Fonts {
    regular: Face<'static>,
    bold: Face<'static>,
    mono: Face<'static>,
    fallbacks: Vec<Face<'static>>,
}

fn leak_face(db: &fontdb::Database, id: fontdb::ID) -> Option<Face<'static>> {
    let (data, index) = db.with_face_data(id, |d, i| (d.to_vec(), i))?;
    let data: &'static [u8] = Box::leak(data.into_boxed_slice());
    Face::parse(data, index).ok()
}

fn query(db: &fontdb::Database, names: &[&str], generic: fontdb::Family, weight: fontdb::Weight) -> Option<Face<'static>> {
    let mut fams: Vec<fontdb::Family> = names.iter().map(|n| fontdb::Family::Name(n)).collect();
    fams.push(generic);
    let q = fontdb::Query { families: &fams, weight, stretch: fontdb::Stretch::Normal, style: fontdb::Style::Normal };
    db.query(&q).and_then(|id| leak_face(db, id))
}

impl Fonts {
    pub fn load() -> Result<Fonts, String> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let sans = ["Inter", "Noto Sans", "Cantarell", "DejaVu Sans", "Liberation Sans", "Roboto", "Ubuntu"];
        let mono = ["JetBrains Mono", "JetBrainsMono Nerd Font", "Noto Sans Mono", "DejaVu Sans Mono", "Liberation Mono"];
        let regular = query(&db, &sans, fontdb::Family::SansSerif, fontdb::Weight::NORMAL)
            .or_else(|| db.faces().next().and_then(|f| leak_face(&db, f.id)))
            .ok_or("no usable font found on this system")?;
        let bold = query(&db, &sans, fontdb::Family::SansSerif, fontdb::Weight::SEMIBOLD)
            .unwrap_or_else(|| regular.clone());
        let mono = query(&db, &mono, fontdb::Family::Monospace, fontdb::Weight::NORMAL)
            .unwrap_or_else(|| regular.clone());
        let mut fallbacks = Vec::new();
        for name in ["Noto Sans CJK JP", "Noto Sans CJK SC", "DejaVu Sans", "Noto Sans Symbols", "Noto Sans Symbols 2"] {
            if let Some(f) = query(&db, &[name], fontdb::Family::Name(name), fontdb::Weight::NORMAL) {
                fallbacks.push(f);
            }
        }
        Ok(Fonts { regular, bold, mono, fallbacks })
    }

    fn primary(&self, style: Style) -> &Face<'static> {
        match style {
            Style::Regular => &self.regular,
            Style::Bold => &self.bold,
            Style::Mono => &self.mono,
        }
    }

    /// Face and glyph for one character, walking the fallback chain.
    fn glyph(&self, style: Style, c: char) -> (&Face<'static>, GlyphId) {
        let p = self.primary(style);
        if let Some(g) = p.glyph_index(c) {
            return (p, g);
        }
        for f in &self.fallbacks {
            if let Some(g) = f.glyph_index(c) {
                return (f, g);
            }
        }
        (p, p.glyph_index('?').unwrap_or(GlyphId(0)))
    }

    fn advance(&self, style: Style, c: char, px: f32) -> f32 {
        let (f, g) = self.glyph(style, c);
        f.glyph_hor_advance(g).unwrap_or(0) as f32 * px / f.units_per_em() as f32
    }

    pub fn measure(&self, text: &str, px: f32, style: Style) -> f32 {
        text.chars().map(|c| self.advance(style, c, px)).sum()
    }

    /// Shorten `text` with an ellipsis so it fits `max_w`. With `middle`, the
    /// end (usually a file extension) is kept.
    pub fn fit(&self, text: &str, px: f32, style: Style, max_w: f32, middle: bool) -> String {
        if self.measure(text, px, style) <= max_w {
            return text.to_string();
        }
        let ell = '…';
        let ell_w = self.advance(style, ell, px);
        let chars: Vec<char> = text.chars().collect();
        let widths: Vec<f32> = chars.iter().map(|&c| self.advance(style, c, px)).collect();
        let budget = max_w - ell_w;
        if budget <= 0.0 {
            return ell.to_string();
        }
        if middle {
            // Keep up to ~40% of the budget for the tail.
            let mut tail_w = 0.0;
            let mut tail = chars.len();
            while tail > 0 && tail_w + widths[tail - 1] <= budget * 0.42 {
                tail -= 1;
                tail_w += widths[tail];
            }
            let mut head_w = 0.0;
            let mut head = 0;
            while head < tail && head_w + widths[head] <= budget - tail_w {
                head_w += widths[head];
                head += 1;
            }
            let mut s: String = chars[..head].iter().collect();
            s.push(ell);
            s.extend(&chars[tail..]);
            s
        } else {
            let mut w = 0.0;
            let mut n = 0;
            while n < chars.len() && w + widths[n] <= budget {
                w += widths[n];
                n += 1;
            }
            let mut s: String = chars[..n].iter().collect::<String>().trim_end().to_string();
            s.push(ell);
            s
        }
    }

    /// Vertical metrics of the primary face at `px`: (ascent, descent<0).
    pub fn metrics(&self, px: f32, style: Style) -> (f32, f32) {
        let f = self.primary(style);
        let s = px / f.units_per_em() as f32;
        (f.ascender() as f32 * s, f.descender() as f32 * s)
    }

    /// Outline of a whole string with its baseline at y = 0 and pen at x = 0.
    pub fn path(&self, text: &str, px: f32, style: Style) -> Option<tiny_skia::Path> {
        let mut pb = Outline { pb: PathBuilder::new(), dx: 0.0, dy: 0.0, s: 1.0 };
        let mut pen = 0.0f32;
        for c in text.chars() {
            let (f, g) = self.glyph(style, c);
            let s = px / f.units_per_em() as f32;
            pb.dx = pen;
            pb.s = s;
            f.outline_glyph(g, &mut pb);
            pen += f.glyph_hor_advance(g).unwrap_or(0) as f32 * s;
        }
        pb.pb.finish()
    }

    /// Rasterize a label into its own pixmap (device pixels). The text's left
    /// edge sits at `pad` and its baseline at `pad + ascent`.
    pub fn render(&self, text: &str, px: f32, style: Style, color: Color, halo: Option<Color>) -> Option<(Pixmap, f32)> {
        let (asc, desc) = self.metrics(px, style);
        let halo_w = if halo.is_some() { (px * 0.17).max(1.8) } else { 0.0 };
        let pad = halo_w.ceil() + 1.0;
        let w = self.measure(text, px, style).ceil() + pad * 2.0;
        let h = (asc - desc).ceil() + pad * 2.0;
        let mut pm = Pixmap::new(w.max(1.0) as u32, h.max(1.0) as u32)?;
        let Some(path) = self.path(text, px, style) else { return Some((pm, pad)) }; // blank text
        let t = Transform::from_translate(pad, pad + asc);
        if let Some(hc) = halo {
            let mut paint = Paint::default();
            paint.set_color(hc);
            paint.anti_alias = true;
            let stroke = Stroke { width: halo_w * 2.0, line_join: LineJoin::Round, line_cap: LineCap::Round, ..Default::default() };
            pm.stroke_path(&path, &paint, &stroke, t, None);
        }
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, t, None);
        Some((pm, pad))
    }
}

struct Outline {
    pb: PathBuilder,
    dx: f32,
    dy: f32,
    s: f32,
}

impl Outline {
    fn p(&self, x: f32, y: f32) -> (f32, f32) {
        (self.dx + x * self.s, self.dy - y * self.s)
    }
}

impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.p(x, y);
        self.pb.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.p(x, y);
        self.pb.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x1, y1) = self.p(x1, y1);
        let (x, y) = self.p(x, y);
        self.pb.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x1, y1) = self.p(x1, y1);
        let (x2, y2) = self.p(x2, y2);
        let (x, y) = self.p(x, y);
        self.pb.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.pb.close();
    }
}
