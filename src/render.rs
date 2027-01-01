//! Drawing. Everything is laid out in logical pixels and drawn at the
//! output's (possibly fractional) scale, straight into the shm buffer.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, Mask, Paint, PathBuilder, Pattern,
    Pixmap, PixmapMut, PixmapPaint, Point, RadialGradient, Rect as SkRect, SpreadMode, Stroke, StrokeDash,
    Transform,
};

use crate::layout::{CardDims, Layout, Node, NodeKind};
use crate::scan::{now_secs, Entry, Kind};
use crate::text::{Fonts, Style};
use crate::theme::Theme;
use crate::thumbs::{Size, Thumb};
use crate::ui::{self, ease_out_back, ease_out_cubic, Icon, Rect, Sort, Target, Ui, PANEL_ROW, SEARCH_ROW};


fn rgba(c: (u8, u8, u8), a: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}
fn white(a: f32) -> Color {
    rgba((255, 255, 255), a)
}
fn black(a: f32) -> Color {
    rgba((0, 0, 0), a)
}

pub fn kind_color(k: Kind) -> (u8, u8, u8) {
    match k {
        Kind::Dir => (255, 46, 136),
        Kind::Image => (46, 196, 150),
        Kind::Video => (255, 96, 70),
        Kind::Audio => (255, 180, 0),
        Kind::Pdf => (229, 57, 53),
        Kind::Doc => (66, 133, 244),
        Kind::Sheet => (24, 160, 88),
        Kind::Slides => (245, 150, 0),
        Kind::Archive => (161, 118, 80),
        Kind::Code => (132, 104, 255),
        Kind::Text => (150, 162, 184),
        Kind::Exec => (0, 184, 212),
        Kind::DiskImage => (120, 144, 156),
        Kind::Other => (105, 114, 132),
    }
}

fn ext_label(e: &Entry) -> String {
    match e.name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 5 => ext.to_uppercase(),
        _ => match e.kind {
            Kind::Exec => "EXE".into(),
            _ => "FILE".into(),
        },
    }
}

#[derive(PartialEq, Eq, Hash)]
struct LabelKey {
    text: String,
    px: u32,
    style: Style,
    color: u32,
    halo: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Default)]
pub struct Renderer {
    labels: HashMap<LabelKey, Option<Rc<(Pixmap, f32)>>>,
    /// Finished cards and bubbles, so animation frames only have to move them.
    sprites: HashMap<String, Rc<Pixmap>>,
    mask: Option<(u32, u32, [i32; 4], Mask)>,
    mist: crate::mist::Mist,
}

#[derive(Clone, Copy, Debug)]
struct Anim {
    x: f32,
    y: f32,
    a: f32,
    k: f32,
    /// How far the line from the parent has grown, 0..1.
    e: f32,
}

struct Ctx<'a, 'b> {
    pm: &'a mut PixmapMut<'b>,
    s: f32,
    fonts: &'a Fonts,
    labels: &'a mut HashMap<LabelKey, Option<Rc<(Pixmap, f32)>>>,
    sprites: &'a mut HashMap<String, Rc<Pixmap>>,
    th: Theme,
}

fn rrect_path(r: SkRect, rad: f32) -> Option<tiny_skia::Path> {
    let rad = rad.min(r.width() / 2.0).min(r.height() / 2.0).max(0.0);
    let (x, y, w, h) = (r.x(), r.y(), r.width(), r.height());
    let k = 0.4477 * rad; // cubic approximation of a quarter circle
    let mut pb = PathBuilder::new();
    pb.move_to(x + rad, y);
    pb.line_to(x + w - rad, y);
    pb.cubic_to(x + w - k, y, x + w, y + k, x + w, y + rad);
    pb.line_to(x + w, y + h - rad);
    pb.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - rad, y + h);
    pb.line_to(x + rad, y + h);
    pb.cubic_to(x + k, y + h, x, y + h - k, x, y + h - rad);
    pb.line_to(x, y + rad);
    pb.cubic_to(x, y + k, x + k, y, x + rad, y);
    pb.close();
    pb.finish()
}

impl<'a, 'b> Ctx<'a, 'b> {
    fn dev(&self, r: Rect) -> Option<SkRect> {
        SkRect::from_xywh(r.x * self.s, r.y * self.s, r.w.max(0.01) * self.s, r.h.max(0.01) * self.s)
    }

    fn paint(c: Color) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color(c);
        p.anti_alias = true;
        p
    }

    /// Draw `build`'s output from the sprite cache: it is called once, with a
    /// context whose origin is the sprite's top-left, to make a `w` x `h`
    /// (logical) picture; after that the picture is just copied, with its
    /// top-left at (x, y).
    #[allow(clippy::too_many_arguments)]
    fn sprite(&mut self, key: String, x: f32, y: f32, w: f32, h: f32, a: f32, k: f32, build: &mut dyn FnMut(&mut Ctx)) {
        let s = self.s;
        let pix = match self.sprites.get(&key) {
            Some(p) => p.clone(),
            None => {
                let Some(mut pm) = Pixmap::new((w * s).ceil().max(1.0) as u32, (h * s).ceil().max(1.0) as u32) else { return };
                {
                    let mut target = pm.as_mut();
                    let mut none = HashMap::new();
                    let mut inner = Ctx { pm: &mut target, s, fonts: self.fonts, labels: &mut *self.labels, sprites: &mut none, th: self.th };
                    build(&mut inner);
                }
                let p = Rc::new(pm);
                self.sprites.insert(key, p.clone());
                p
            }
        };
        if (k - 1.0).abs() > 0.004 {
            // Growing or shrinking: scale the finished picture about its centre.
            let paint = PixmapPaint { opacity: a.clamp(0.0, 1.0), blend_mode: tiny_skia::BlendMode::SourceOver, quality: FilterQuality::Bilinear };
            let (cxd, cyd) = ((x + w / 2.0) * s, (y + h / 2.0) * s);
            let t = Transform::from_row(k, 0.0, 0.0, k, cxd - k * pix.width() as f32 / 2.0, cyd - k * pix.height() as f32 / 2.0);
            self.pm.draw_pixmap(0, 0, (*pix).as_ref(), &paint, t, None);
            return;
        }
        let paint = PixmapPaint { opacity: a.clamp(0.0, 1.0), blend_mode: tiny_skia::BlendMode::SourceOver, quality: FilterQuality::Nearest };
        self.pm.draw_pixmap((x * s).round() as i32, (y * s).round() as i32, (*pix).as_ref(), &paint, Transform::identity(), None);
    }

    fn circle(&mut self, x: f32, y: f32, r: f32, c: Color) {
        if let Some(p) = PathBuilder::from_circle(x * self.s, y * self.s, (r * self.s).max(0.1)) {
            self.pm.fill_path(&p, &Self::paint(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    fn bubble(&mut self, x: f32, y: f32, r: f32, base: (u8, u8, u8), a: f32) {
        let s = self.s;
        let Some(p) = PathBuilder::from_circle(x * s, y * s, (r * s).max(0.1)) else { return };
        let light = (
            base.0.saturating_add(60),
            base.1.saturating_add(70),
            base.2.saturating_add(60),
        );
        let shader = RadialGradient::new(
            Point::from_xy((x - r * 0.35) * s, (y - r * 0.4) * s),
            Point::from_xy(x * s, y * s),
            r * s * 1.25,
            vec![GradientStop::new(0.0, rgba(light, a)), GradientStop::new(1.0, rgba(base, a))],
            SpreadMode::Pad,
            Transform::identity(),
        );
        let mut paint = Paint::default();
        paint.anti_alias = true;
        match shader {
            Some(sh) => paint.shader = sh,
            None => paint.set_color(rgba(base, a)),
        }
        self.pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }

    fn ring(&mut self, x: f32, y: f32, r: f32, w: f32, c: Color, dash: bool) {
        if let Some(p) = PathBuilder::from_circle(x * self.s, y * self.s, (r * self.s).max(0.1)) {
            let mut st = Stroke { width: w * self.s, ..Default::default() };
            if dash {
                st.dash = StrokeDash::new(vec![3.0 * self.s, 3.0 * self.s], 0.0);
            }
            self.pm.stroke_path(&p, &Self::paint(c), &st, Transform::identity(), None);
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Color) {
        let s = self.s;
        let mut pb = PathBuilder::new();
        pb.move_to(x0 * s, y0 * s);
        pb.line_to(x1 * s, y1 * s);
        if let Some(p) = pb.finish() {
            let st = Stroke { width: w * s, line_cap: LineCap::Round, ..Default::default() };
            self.pm.stroke_path(&p, &Self::paint(c), &st, Transform::identity(), None);
        }
    }

    fn rrect(&mut self, r: Rect, rad: f32, c: Color) {
        if let Some(p) = self.dev(r).and_then(|d| rrect_path(d, rad * self.s)) {
            self.pm.fill_path(&p, &Self::paint(c), FillRule::Winding, Transform::identity(), None);
        }
    }

    fn rrect_stroke(&mut self, r: Rect, rad: f32, w: f32, c: Color) {
        if let Some(p) = self.dev(r).and_then(|d| rrect_path(d, rad * self.s)) {
            let st = Stroke { width: w * self.s, ..Default::default() };
            self.pm.stroke_path(&p, &Self::paint(c), &st, Transform::identity(), None);
        }
    }

    /// Soft drop shadow made of a few widening translucent rounded rects.
    fn shadow(&mut self, r: Rect, rad: f32, a: f32) {
        for i in 1..=4 {
            let g = i as f32 * 3.0;
            let rr = Rect::new(r.x - g, r.y - g + 4.0, r.w + 2.0 * g, r.h + 2.0 * g);
            self.rrect(rr, rad + g, black(0.07 * a));
        }
    }

    /// Draw an image into `r` (logical), cropped to fill (`cover`) or fitted.
    fn image(&mut self, pix: &Pixmap, r: Rect, rad: f32, a: f32, cover: bool, mask: Option<&Mask>) -> Rect {
        let s = self.s;
        let (iw, ih) = (pix.width() as f32, pix.height() as f32);
        let (dw, dh) = (r.w * s, r.h * s);
        let k = if cover { (dw / iw).max(dh / ih) } else { (dw / iw).min(dh / ih) };
        let (w, h) = (iw * k, ih * k);
        let (x, y) = (r.x * s + (dw - w) / 2.0, r.y * s + (dh - h) / 2.0);
        let shown = if cover { r } else { Rect::new(x / s, y / s, w / s, h / s) };
        let q = if k < 0.6 { FilterQuality::Bilinear } else { FilterQuality::Bicubic };
        let pat = Pattern::new(pix.as_ref(), SpreadMode::Pad, q, a, Transform::from_row(k, 0.0, 0.0, k, x, y));
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.shader = pat;
        if let Some(p) = self.dev(shown).and_then(|d| rrect_path(d, rad * s)) {
            self.pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), mask);
        }
        shown
    }

    fn label(&mut self, text: &str, px: f32, style: Style, color: Color, halo: bool) -> Option<Rc<(Pixmap, f32)>> {
        let c = color.to_color_u8();
        let key = LabelKey {
            text: text.to_string(),
            px: (px * self.s * 8.0).round() as u32,
            style,
            color: u32::from_be_bytes([c.red(), c.green(), c.blue(), c.alpha()]),
            halo,
        };
        if let Some(v) = self.labels.get(&key) {
            return v.clone();
        }
        let v = self
            .fonts
            .render(text, px * self.s, style, color, halo.then(|| black(0.85)))
            .map(Rc::new);
        self.labels.insert(key, v.clone());
        v
    }

    /// Draw text with its box's top edge at `y`. Returns the width (logical).
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, text: &str, x: f32, y: f32, px: f32, style: Style, color: Color, halo: bool, align: Align, a: f32, mask: Option<&Mask>) -> f32 {
        if text.is_empty() || a <= 0.01 {
            return 0.0;
        }
        let Some(l) = self.label(text, px, style, color, halo) else { return 0.0 };
        let (pix, pad) = (&l.0, l.1);
        let w_dev = pix.width() as f32 - 2.0 * pad;
        let s = self.s;
        let x_dev = match align {
            Align::Left => x * s,
            Align::Center => x * s - w_dev / 2.0,
            Align::Right => x * s - w_dev,
        };
        let paint = PixmapPaint { opacity: a.min(1.0), ..Default::default() };
        self.pm.draw_pixmap(
            (x_dev - pad).round() as i32,
            (y * s - pad).round() as i32,
            pix.as_ref(),
            &paint,
            Transform::identity(),
            mask,
        );
        w_dev / s
    }

    fn fit(&self, text: &str, px: f32, style: Style, max_w: f32, middle: bool) -> String {
        self.fonts.fit(text, px, style, max_w, middle)
    }

    /// A solid folder mark centred at (x, y), `h` half as wide as it is drawn.
    fn folder(&mut self, x: f32, y: f32, h: f32, c: Color) {
        let (s, t) = (self.s, h * 0.76);
        let mut pb = PathBuilder::new();
        let pts = [(-h, -t), (-h * 0.2, -t), (h * 0.06, -t * 0.62), (h, -t * 0.62), (h, t), (-h, t)];
        pb.move_to((x + pts[0].0) * s, (y + pts[0].1) * s);
        for p in &pts[1..] {
            pb.line_to((x + p.0) * s, (y + p.1) * s);
        }
        pb.close();
        if let Some(p) = pb.finish() {
            self.pm.fill_path(&p, &Self::paint(c), FillRule::Winding, Transform::identity(), None);
            // Stroking the same shape rounds its corners.
            let st = Stroke { width: h * 0.16 * s, line_join: LineJoin::Round, ..Default::default() };
            if c.alpha() >= 1.0 {
                self.pm.stroke_path(&p, &Self::paint(c), &st, Transform::identity(), None);
            }
        }
    }

    fn icon(&mut self, icon: Icon, x: f32, y: f32, c: Color) {
        let s = self.s;
        let mut pb = PathBuilder::new();
        let mut fill_dot: Option<(f32, f32, f32)> = None;
        let p = |pb: &mut PathBuilder, pts: &[(f32, f32)]| {
            pb.move_to((x + pts[0].0) * s, (y + pts[0].1) * s);
            for q in &pts[1..] {
                pb.line_to((x + q.0) * s, (y + q.1) * s);
            }
        };
        match icon {
            Icon::Back => {
                p(&mut pb, &[(16.0, 10.0), (4.5, 10.0)]);
                p(&mut pb, &[(9.5, 5.0), (4.5, 10.0), (9.5, 15.0)]);
            }
            Icon::Home => {
                p(&mut pb, &[(2.5, 10.0), (10.0, 3.5), (17.5, 10.0)]);
                p(&mut pb, &[(5.0, 8.5), (5.0, 16.5), (15.0, 16.5), (15.0, 8.5)]);
                p(&mut pb, &[(8.5, 16.5), (8.5, 12.0), (11.5, 12.0), (11.5, 16.5)]);
            }
            Icon::Folder => {
                p(&mut pb, &[(2.5, 5.0), (8.0, 5.0), (9.8, 7.0), (17.5, 7.0), (17.5, 15.5), (2.5, 15.5), (2.5, 5.0)]);
            }
            Icon::Drive => {
                p(&mut pb, &[(2.5, 6.5), (17.5, 6.5), (17.5, 14.0), (2.5, 14.0), (2.5, 6.5)]);
                fill_dot = Some((14.0, 10.25, 1.3));
            }
            Icon::Eye => {
                pb.move_to((x + 2.0) * s, (y + 10.0) * s);
                pb.quad_to((x + 10.0) * s, (y + 2.5) * s, (x + 18.0) * s, (y + 10.0) * s);
                pb.quad_to((x + 10.0) * s, (y + 17.5) * s, (x + 2.0) * s, (y + 10.0) * s);
                fill_dot = Some((10.0, 10.0, 2.6));
            }
            Icon::Files => {
                p(&mut pb, &[(9.0, 4.0), (3.5, 4.0), (3.5, 16.5), (16.0, 16.5), (16.0, 11.0)]);
                p(&mut pb, &[(12.0, 3.5), (16.5, 3.5), (16.5, 8.0)]);
                p(&mut pb, &[(16.5, 3.5), (9.5, 10.5)]);
            }
            Icon::Close => {
                p(&mut pb, &[(5.0, 5.0), (15.0, 15.0)]);
                p(&mut pb, &[(15.0, 5.0), (5.0, 15.0)]);
            }
        }
        if let Some(path) = pb.finish() {
            let st = Stroke { width: 1.7 * s, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            self.pm.stroke_path(&path, &Self::paint(c), &st, Transform::identity(), None);
        }
        if let Some((dx, dy, r)) = fill_dot {
            self.circle(x + dx, y + dy, r, c);
        }
    }

    /// Rounded colour tile with the file extension, for files without a thumbnail.
    fn kind_tile(&mut self, e: &Entry, r: Rect, rad: f32, a: f32, mask: Option<&Mask>) {
        let c = kind_color(e.kind);
        if let Some(p) = self.dev(r).and_then(|d| rrect_path(d, rad * self.s)) {
            let shader = tiny_skia::LinearGradient::new(
                Point::from_xy(r.x * self.s, r.y * self.s),
                Point::from_xy(r.x * self.s, r.bottom() * self.s),
                vec![
                    GradientStop::new(0.0, rgba((c.0.saturating_add(30), c.1.saturating_add(30), c.2.saturating_add(30)), a)),
                    GradientStop::new(1.0, rgba(c, a)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            );
            let mut paint = Paint::default();
            paint.anti_alias = true;
            match shader {
                Some(sh) => paint.shader = sh,
                None => paint.set_color(rgba(c, a)),
            }
            self.pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), mask);
        }
        if r.w >= 18.0 {
            let label = ext_label(e);
            let px = (r.w * 0.28).clamp(7.5, 30.0);
            let label = self.fit(&label, px, Style::Bold, r.w - 4.0, false);
            self.text(&label, r.x + r.w / 2.0, r.y + r.h / 2.0 - px * 0.62, px, Style::Bold, white(0.95), false, Align::Center, a, mask);
        }
    }
}

impl Renderer {
    pub fn draw(&mut self, ui: &mut Ui, pm: &mut PixmapMut, s: f32, now: Instant) {
        if self.labels.len() > 4000 {
            self.labels.clear();
        }
        ui.tick(now);
        // The whole background dims in while the bubbles grow.
        let dim = ui.dim * ease_out_cubic(now.saturating_duration_since(ui.opened_at).as_secs_f32() / 0.45);
        let fonts = ui.fonts.clone();
        if self.sprites.len() > 600 {
            self.sprites.clear();
        }

        // Fade the whole scene in on open.
        let open_a = ease_out_cubic(now.saturating_duration_since(ui.opened_at).as_secs_f32() / 0.22);

        let panel_p = ui.panel.as_ref().map(|p| ease_out_cubic(p.progress(now))).unwrap_or(0.0);
        let since = |t: Instant| now.saturating_duration_since(t).as_secs_f32();
        let sprouts = ui.sprouts();
        let view = ui.search.as_ref().map(|s| {
            let o = (since(s.open_t0) / 0.2).min(1.0);
            SearchView { sp: ease_out_cubic(since(s.t0) / 0.25), op: ease_out_cubic(if s.open { o } else { 1.0 - o }), since_t0: since(s.t0), since_changed: since(s.changed) }
        });
        let (sp, op) = view.as_ref().map(|v| (v.sp, v.op)).unwrap_or((0.0, 0.0));
        let scene_a = open_a * (1.0 - 0.55 * panel_p) * (1.0 - 0.6 * op);

        // Take the layout out so nodes can be drawn while thumbnails are requested.
        ui.status_line = ui.status();
        let layout = ui.layout.take();
        let trans = ui.trans.take();
        let moves = layout.as_ref().map(|l| animate(trans.as_ref(), l, now));

        // The soft dark halo under everything, tapering away to nothing.
        if ui.halo > 0.01 {
            let m = &mut self.mist;
            m.begin(ui.w, ui.h);
            let stamp = |m: &mut crate::mist::Mist, l: &Layout, n: &Node, an: &Anim, pa: Option<&Anim>| {
                let v = an.a.min(1.0);
                if let (Some(par), Some(pa)) = (n.parent, pa) {
                    if l.nodes[par].depth > 0 && an.e > 0.0 {
                        m.line(pa.x, pa.y, pa.x + (an.x - pa.x) * an.e, pa.y + (an.y - pa.y) * an.e, 22.0, pa.a.min(1.0));
                    }
                }
                let k = an.k.min(1.0);
                match n.kind {
                    NodeKind::Root => {}
                    NodeKind::Files => m.rect(an.x - (n.w / 2.0 + 10.0) * k, an.y - (n.h / 2.0 + 10.0) * k, (n.w + 20.0) * k, (n.h + 20.0) * k, v),
                    _ => {
                        m.circle(an.x, an.y, (n.r + 14.0) * k, v);
                        let hw = (n.name.chars().count() as f32 * n.font * 0.58).min(n.label_w.max(20.0)) / 2.0 + 9.0;
                        m.rect(an.x - hw, an.y + n.r * k, hw * 2.0, n.font + 12.0, v * k);
                    }
                }
            };
            if let (Some(l), Some((anims, ghosts))) = (layout.as_ref(), moves.as_ref()) {
                if let Some(old) = trans.as_ref().and_then(|t| t.old.as_ref()) {
                    for (j, a) in ghosts {
                        stamp(m, old, &old.nodes[*j], a, None);
                    }
                }
                for (i, n) in l.nodes.iter().enumerate() {
                    stamp(m, l, n, &anims[i], n.parent.map(|p| &anims[p]));
                }
            }
            let pad = 8.0;
            let d = ui.dock_rect;
            m.rect(d.x - pad, d.y - pad, d.w + 2.0 * pad, d.h + 2.0 * pad, open_a);
            if !ui.crumbs.is_empty() || ui.search.is_some() {
                let c = ui.crumb_rect;
                m.rect(c.x - pad, c.y - pad, c.w + 2.0 * pad, c.h + 2.0 * pad, open_a);
            }
            // It reaches out last, once things have grown into place.
            let reach = trans.as_ref().map_or(1.0, |t| ease_out_cubic((since(t.t0) - 0.16) / (ui::TRANSITION.as_secs_f32() - 0.16)));
            let (bw, bh) = (pm.width(), pm.height());
            let floor = dim.max(0.3 * sp * ui.halo);
            m.paint(pm.data_mut(), bw, bh, 0.26 * (1.0 - reach), (ui.halo * open_a).max(floor), floor, trans.is_none() && open_a >= 1.0);
        } else {
            pm.fill(if dim > 0.0 { black(dim) } else { Color::TRANSPARENT });
        }
        let mut cx = Ctx { pm, s, fonts: &fonts, labels: &mut self.labels, sprites: &mut self.sprites, th: ui.theme };
        if op > 0.0 {
            let w = cx.pm.width() as f32 / s;
            let h = cx.pm.height() as f32 / s;
            cx.rrect(Rect::new(0.0, 0.0, w, h), 0.0, black(0.34 * op));
        }
        if panel_p > 0.0 {
            // Darken behind the list so it reads as being in front.
            let w = cx.pm.width() as f32 / s;
            let h = cx.pm.height() as f32 / s;
            cx.rrect(Rect::new(0.0, 0.0, w, h), 0.0, black(0.32 * panel_p));
        }

        if let (Some(l), Some((anims, ghosts))) = (layout.as_ref(), moves) {

            // While searching, main folders with matches stay lit, the rest dim,
            // and everything hanging off them steps aside for the matches.
            let lit: std::collections::HashSet<usize> = sprouts.iter().map(|s| s.node).collect();
            let fac = |i: usize| -> f32 {
                let n = &l.nodes[i];
                if sp <= 0.0 || n.depth == 0 {
                    1.0
                } else if n.depth == 1 && n.kind != NodeKind::Files {
                    if lit.contains(&i) { 1.0 } else { 1.0 - 0.72 * sp }
                } else {
                    1.0 - sp
                }
            };
            // Ghosts of the previous layout fade out underneath.
            if let Some(old) = trans.as_ref().and_then(|t| t.old.as_ref()).filter(|_| !ghosts.is_empty()) {
                let ga: HashMap<usize, Anim> = ghosts.iter().cloned().collect();
                for (j, a) in &ghosts {
                    let n = &old.nodes[*j];
                    if let Some(par) = n.parent {
                        let pa = ga.get(&par).copied().unwrap_or(Anim { x: old.nodes[par].x, y: old.nodes[par].y, a: a.a, k: 1.0, e: 1.0 });
                        draw_edge(&mut cx, &old.nodes[par], n, pa, *a, a.a * scene_a);
                    }
                }
                for (j, a) in &ghosts {
                    draw_node(&mut cx, ui, old, *j, *a, scene_a, false, None);
                }
            }
            for (i, n) in l.nodes.iter().enumerate() {
                if let Some(par) = n.parent {
                    draw_edge(&mut cx, &l.nodes[par], n, anims[par], anims[i], anims[par].a * scene_a * fac(i));
                }
            }
            if let Some(v) = view.as_ref() {
                draw_search_fan(&mut cx, l, &sprouts, v, (ui.w / 2.0, 47.0), scene_a);
            }
            let hover = ui.hover.clone();
            // Cards above bubbles; deeper bubbles first so the root ends on top.
            let mut order: Vec<usize> = (0..l.nodes.len()).collect();
            order.sort_by_key(|&i| (l.nodes[i].kind == NodeKind::Files, std::cmp::Reverse(l.nodes[i].depth)));
            for i in order {
                draw_node(&mut cx, ui, l, i, anims[i], scene_a * fac(i), true, hover.as_ref());
            }
            if let Some(v) = view.as_ref() {
                draw_search_over(&mut cx, l, &sprouts, v, hover.as_ref(), scene_a);
            }
        }
        ui.layout = layout;
        ui.trans = trans;

        draw_chrome(&mut cx, ui, open_a);
        draw_search_bar(&mut cx, ui, now, open_a);
        draw_search_boxes(&mut cx, ui, op, &mut self.mask);
        draw_panel(&mut cx, ui, now, &mut self.mask);
        draw_preview(&mut cx, ui, now, &mut self.mask);
    }
}

/// Current animated position of every node, plus fading ghosts of the
/// previous layout.
struct SearchView {
    /// Search fading in.
    sp: f32,
    /// Result boxes fading in.
    op: f32,
    since_t0: f32,
    since_changed: f32,
}

type Pt = (f32, f32);

fn bez(p: &[Pt; 4], t: f32) -> Pt {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (a * p[0].0 + b * p[1].0 + c * p[2].0 + d * p[3].0, a * p[0].1 + b * p[1].1 + c * p[2].1 + d * p[3].1)
}

/// A cubic curve drawn from its start up to `t_end` of its length.
fn curve(cx: &mut Ctx, p: &[Pt; 4], t_end: f32, w: f32, c: Color) {
    let t_end = t_end.clamp(0.0, 1.0);
    if t_end <= 0.01 {
        return;
    }
    let s = cx.s;
    let mut pb = PathBuilder::new();
    pb.move_to(p[0].0 * s, p[0].1 * s);
    let steps = 28;
    for k in 1..=steps {
        let (x, y) = bez(p, t_end * k as f32 / steps as f32);
        pb.line_to(x * s, y * s);
    }
    if let Some(path) = pb.finish() {
        let st = Stroke { width: w * s, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        cx.pm.stroke_path(&path, &Ctx::paint(c), &st, Transform::identity(), None);
    }
}

fn magnifier(cx: &mut Ctx, x: f32, y: f32, c: Color) {
    cx.ring(x - 1.5, y - 1.5, 5.5, 1.8, c, false);
    cx.line(x + 2.6, y + 2.6, x + 7.0, y + 7.0, 1.9, c);
}

/// Paths from the search bar to every main folder that holds a match, with
/// a pulse sent down each one per keystroke: under the bubbles.
fn draw_search_fan(cx: &mut Ctx, l: &Layout, sprouts: &[ui::Sprout], v: &SearchView, origin: Pt, a: f32) {
    let a = a * v.sp;
    if a <= 0.01 {
        return;
    }
    let (acc, light) = (cx.th.accent, cx.th.accent_light);
    for (k, sp) in sprouts.iter().enumerate() {
        let n = &l.nodes[sp.node];
        if n.kind == NodeKind::Files {
            continue;
        }
        let target = (n.x, n.y - n.r - 3.0);
        let dy = (target.1 - origin.1).max(20.0);
        let p = [origin, (origin.0, origin.1 + dy * 0.55), (target.0, target.1 - dy * 0.55), target];
        let grow = ease_out_cubic((v.since_t0 - 0.015 * k as f32) / 0.45);
        let w = (1.3 + (sp.count as f32).ln().max(0.0) * 0.42).min(3.6);
        curve(cx, &p, grow, w + 2.2, black(0.22 * a));
        curve(cx, &p, grow, w, rgba(light, 0.62 * a));
        // The keystroke's pulse, then slower ones while things settle.
        let tp = v.since_changed / 0.5;
        if tp < 1.0 && grow >= 1.0 {
            let (x, y) = bez(&p, ease_out_cubic(tp));
            cx.circle(x, y, 7.0, rgba(acc, 0.35 * a));
            cx.circle(x, y, 3.6, white(a));
        }
        let fade = (1.0 - v.since_changed / 4.0).clamp(0.0, 1.0);
        if fade > 0.0 && grow >= 1.0 {
            let ph = (v.since_t0 * 0.42 + k as f32 * 0.137).fract();
            let (x, y) = bez(&p, ph);
            cx.circle(x, y, 2.6, white(0.8 * a * fade));
        }
    }
}

/// Match counts on the lit folders and their best matches branching out
/// beside them: over the bubbles.
fn draw_search_over(cx: &mut Ctx, l: &Layout, sprouts: &[ui::Sprout], v: &SearchView, hover: Option<&Target>, a: f32) {
    let a = a * v.sp;
    if a <= 0.01 {
        return;
    }
    let th = cx.th;
    for sp in sprouts {
        let n = &l.nodes[sp.node];
        let is_card = n.kind == NodeKind::Files;
        if !is_card {
            let glow = 0.75 + 0.25 * (v.since_t0 * 3.0).sin();
            cx.ring(n.x, n.y, n.r + 4.5, if sp.own { 4.0 } else { 2.4 }, rgba(th.accent_light, a * glow), false);
            // Count badge.
            let txt = if sp.count > 999 { "999+".to_string() } else { sp.count.to_string() };
            let tw = cx.fonts.measure(&txt, 12.0, Style::Bold);
            let (bw, bh) = ((tw + 14.0).max(24.0), 22.0);
            let br = Rect::centered(n.x + n.r * 0.74, n.y - n.r * 0.74, bw, bh);
            cx.rrect(Rect::new(br.x - 1.5, br.y - 1.5, bw + 3.0, bh + 3.0), 12.5, rgba(th.bg, a));
            cx.rrect(br, 11.0, white(a));
            cx.text(&txt, br.x + bw / 2.0, br.y + 3.6, 12.0, Style::Bold, rgba(th.bg, 1.0), false, Align::Center, a, None);
        }
        for (k, (r, h)) in sp.rows.iter().enumerate() {
            let g = ease_out_cubic((v.since_changed.min(v.since_t0 + 10.0) - 0.05 * k as f32) / 0.3);
            if g <= 0.01 {
                continue;
            }
            let cy = r.y + r.h / 2.0;
            if !is_card {
                let (x0, x1) = (n.x + n.r + 2.0, r.x);
                let mid = x0 + (x1 - x0) * 0.5;
                let p = [(x0, n.y), (mid, n.y), (mid, cy), (x1, cy)];
                curve(cx, &p, g, 1.8, rgba(th.accent_light, 0.7 * a));
            }
            let ra = a * g;
            cx.rrect(*r, 10.0, rgba(th.bg, 0.93 * ra));
            cx.rrect_stroke(*r, 10.0, 1.0, rgba(th.accent_light, 0.4 * ra));
            if hover == Some(&Target::Sprout(sp.node, k)) {
                cx.rrect(*r, 10.0, white(0.14 * ra));
            }
            let dot = if h.entry.is_dir { th.accent } else { kind_color(h.entry.kind) };
            cx.circle(r.x + 13.0, cy, 5.0, rgba(dot, ra));
            if h.entry.is_dir {
                cx.ring(r.x + 13.0, cy, 5.0, 1.2, white(0.9 * ra), false);
            }
            let avail = r.w - 32.0;
            let name = cx.fit(&h.entry.name, 12.5, Style::Bold, avail * if h.rel.is_empty() { 1.0 } else { 0.62 }, true);
            let nw = cx.text(&name, r.x + 24.0, cy - 8.0, 12.5, Style::Bold, white(0.98), false, Align::Left, ra, None);
            if !h.rel.is_empty() && avail - nw > 40.0 {
                let rel = cx.fit(&h.rel, 11.0, Style::Regular, avail - nw - 10.0, true);
                cx.text(&rel, r.right() - 8.0, cy - 6.6, 11.0, Style::Regular, white(0.5), false, Align::Right, ra, None);
            }
        }
    }
}

fn draw_search_bar(cx: &mut Ctx, ui: &Ui, now: Instant, a: f32) {
    let Some(s) = ui.search.as_ref() else { return };
    let t = now.saturating_duration_since(s.t0).as_secs_f32();
    let a = a * ease_out_cubic(t / 0.18);
    let info = match (s.res.total, s.index.done()) {
        (0, true) => "no matches".to_string(),
        (0, false) => "searching…".to_string(),
        (n, done) => format!("{n}{} match{}", if done { "" } else { "+" }, if n == 1 { "" } else { "es" }),
    };
    let q = cx.fit(&s.query, 16.0, Style::Bold, ui.w * 0.45, false);
    let (qw, iw) = (cx.fonts.measure(&q, 16.0, Style::Bold), cx.fonts.measure(&info, 12.5, Style::Regular));
    let w = (qw + iw + 104.0).clamp(340.0f32.min(ui.w - 24.0), ui.w - 24.0);
    let r = Rect::new(ui.w / 2.0 - w / 2.0, 8.0, w, 39.0);
    cx.shadow(r, 19.5, a);
    cx.rrect(r, 19.5, rgba(cx.th.bg, 0.94 * a));
    cx.rrect_stroke(r, 19.5, 1.6, rgba(cx.th.accent, a));
    magnifier(cx, r.x + 22.0, r.y + r.h / 2.0, rgba(cx.th.accent_light, a));
    let tw = cx.text(&q, r.x + 42.0, r.y + 9.5, 16.0, Style::Bold, white(1.0), false, Align::Left, a, None);
    // Caret: solid while typing, blinking after.
    let since = now.saturating_duration_since(s.changed).as_secs_f32();
    if since < 0.6 || (since * 1.6).fract() < 0.55 {
        cx.line(r.x + 44.0 + tw, r.y + 10.0, r.x + 44.0 + tw, r.bottom() - 10.0, 1.8, rgba(cx.th.accent_light, a));
    }
    cx.text(&info, r.right() - 18.0, r.y + 12.0, 12.5, Style::Regular, white(0.6), false, Align::Right, a, None);
}

/// The two result boxes after Enter: folders on the left, files on the right.
fn draw_search_boxes(cx: &mut Ctx, ui: &mut Ui, op: f32, mask_cache: &mut Option<(u32, u32, [i32; 4], Mask)>) {
    if op <= 0.01 {
        return;
    }
    let Some(s) = ui.search.as_ref() else { return };
    let boxes = ui.search_boxes();
    let now_s = now_secs();
    let th = cx.th;
    let (sel, open, scroll) = (s.sel, s.open, s.scroll);
    let hover = ui.hover.clone();
    let lists: [Vec<crate::search::Hit>; 2] = [s.res.folders.clone(), s.res.files.clone()];
    for (col, b) in boxes.iter().enumerate() {
        // Slide up a little as they appear.
        let b = Rect::new(b.x, b.y + (1.0 - op) * 18.0, b.w, b.h);
        let a = op;
        cx.shadow(b, 16.0, a);
        cx.rrect(b, 16.0, rgba(th.bg, 0.95 * a));
        cx.rrect_stroke(b, 16.0, 1.0, if open && sel.0 == col { rgba(th.accent, 0.8 * a) } else { white(0.13 * a) });
        let list = &lists[col];
        let title = if col == 0 { "Folders" } else { "Files" };
        let tw = cx.text(title, b.x + 20.0, b.y + 13.0, 16.0, Style::Bold, white(1.0), false, Align::Left, a, None);
        let n = if list.len() >= 300 { "300+".to_string() } else { list.len().to_string() };
        cx.text(&n, b.x + 30.0 + tw, b.y + 15.5, 13.0, Style::Regular, white(0.55), false, Align::Left, a, None);
        let lr = Ui::search_list_rect(&b);
        if list.is_empty() {
            let msg = if col == 0 { "No folders match" } else { "No files match" };
            cx.text(msg, b.x + b.w / 2.0, lr.y + 30.0, 13.5, Style::Regular, white(0.45), false, Align::Center, a, None);
            continue;
        }
        let (pw, ph) = (cx.pm.width(), cx.pm.height());
        let Some(dev) = cx.dev(lr) else { continue };
        let mask_owned = clip_mask(mask_cache, pw, ph, dev).cloned();
        let mask = mask_owned.as_ref();
        let sc = scroll[col];
        let first = (sc / SEARCH_ROW).floor().max(0.0) as usize;
        let last = (((sc + lr.h) / SEARCH_ROW).ceil() as usize).min(list.len());
        for i in first..last {
            let h = &list[i];
            let e = &h.entry;
            let y = lr.y + i as f32 * SEARCH_ROW - sc;
            let row = Rect::new(lr.x + 8.0, y + 2.0, lr.w - 16.0, SEARCH_ROW - 4.0);
            if sel == (col, i) {
                cx.rrect(row, 9.0, rgba(th.accent, 0.34 * a));
            } else if hover == Some(Target::SearchRow(col, i)) {
                cx.rrect(row, 9.0, white(0.08 * a));
            }
            let tr = Rect::new(row.x + 7.0, row.y + 5.0, row.h - 10.0, row.h - 10.0);
            if e.is_dir {
                cx.rrect(tr, 7.0, rgba(th.accent, 0.92 * a));
                cx.icon(Icon::Folder, tr.x + tr.w / 2.0 - 10.0, tr.y + tr.h / 2.0 - 10.0, rgba(th.on_accent, 0.95 * a));
            } else {
                match ui.thumbs.get(e, Size::Small) {
                    Some(Thumb::Image(pix)) => {
                        cx.image(&pix, tr, 6.0, a, true, mask);
                    }
                    _ => cx.kind_tile(e, tr, 6.0, a, mask),
                }
            }
            let date = ui::date_time(e.mtime, now_s);
            let x = tr.right() + 12.0;
            let name_w = row.right() - 132.0 - x;
            let name = cx.fit(&e.name, 14.0, Style::Regular, name_w, true);
            cx.text(&name, x, row.y + 4.5, 14.0, Style::Regular, white(0.98), false, Align::Left, a, mask);
            let place = if h.rel.is_empty() { "here".to_string() } else { h.rel.clone() };
            let place = cx.fit(&place, 11.5, Style::Regular, name_w, true);
            cx.text(&place, x, row.y + 23.5, 11.5, Style::Regular, white(0.5), false, Align::Left, a, mask);
            cx.text(&date, row.right() - 10.0, row.y + 12.5, 12.0, Style::Regular, white(0.58), false, Align::Right, a, mask);
        }
        let total_h = list.len() as f32 * SEARCH_ROW;
        if total_h > lr.h {
            let track = lr.h - 8.0;
            let bar = (lr.h / total_h * track).max(28.0);
            let y = lr.y + 4.0 + (track - bar) * (sc / (total_h - lr.h));
            cx.rrect(Rect::new(lr.right() - 6.0, y, 3.5, bar), 2.0, white(0.3 * a));
        }
    }
}

fn animate(trans: Option<&ui::Transition>, l: &Layout, now: Instant) -> (Vec<Anim>, Vec<(usize, Anim)>) {
    let fin = |n: &Node| Anim { x: n.x, y: n.y, a: 1.0, k: 1.0, e: 1.0 };
    let Some(tr) = trans else {
        return (l.nodes.iter().map(fin).collect(), vec![]);
    };
    let p = (now.saturating_duration_since(tr.t0).as_secs_f32() / ui::TRANSITION.as_secs_f32()).clamp(0.0, 1.0);
    let old = tr.old.as_ref();
    let old_keys: HashMap<&str, usize> = old
        .map(|o| o.nodes.iter().enumerate().map(|(j, n)| (n.key.as_str(), j)).collect())
        .unwrap_or_default();
    let mut anims: Vec<Anim> = Vec::with_capacity(l.nodes.len());
    let mut starts: Vec<f32> = Vec::with_capacity(l.nodes.len());
    let secs = now.saturating_duration_since(tr.t0).as_secs_f32();
    let main_total = l.nodes.iter().filter(|n| n.depth <= 1).count().max(1) as f32;
    let mut mains = 0usize;
    let e = ease_out_cubic((p * 1.5).min(1.0));
    for n in &l.nodes {
        // Something that was already on screen glides to its new place.
        if let (Some(o), Some(&j)) = (old, old_keys.get(n.key.as_str())) {
            let on = &o.nodes[j];
            let k = if n.r > 0.0 && on.r > 0.0 { (on.r + (n.r - on.r) * e) / n.r } else { 1.0 };
            anims.push(Anim { x: on.x + (n.x - on.x) * e, y: on.y + (n.y - on.y) * e, a: 1.0, k, e: 1.0 });
            starts.push(0.0);
            continue;
        }
        // Everything new grows from a point where it belongs: main folders
        // first, then a line sprouts to each thing hanging off them and that
        // grows at the end of it.
        let main = n.depth <= 1;
        let wait = if old.is_some() { 0.05 } else { 0.0 };
        let (t_edge, t_node, grow) = match n.parent {
            Some(par) if !main => (starts[par] + 0.09, starts[par] + 0.14, 0.14),
            _ => {
                let t = wait + 0.05 * (mains as f32 / main_total);
                mains += 1;
                (t, t, 0.17)
            }
        };
        starts.push(t_node);
        let lt = ((secs - t_node) / grow).clamp(0.0, 1.0);
        let k = if lt <= 0.0 { 0.0 } else { ease_out_back(lt).max(0.02) };
        let e = if main { 1.0 } else { ease_out_cubic((secs - t_edge) / 0.09) };
        anims.push(Anim { x: n.x, y: n.y, a: (lt * 2.5).min(1.0), k, e });
    }
    let mut ghosts = vec![];
    if let Some(o) = old {
        let new_keys: std::collections::HashSet<&str> = l.nodes.iter().map(|n| n.key.as_str()).collect();
        // The old view clears out fast, zooming toward (or away from) the same point.
        let fade = 1.0 - ease_out_cubic((p * 2.4).min(1.0));
        if fade > 0.0 {
            let (ox, oy) = if tr.zoom_in { tr.origin.unwrap_or((o.cx, o.cy)) } else { (o.cx, o.cy) };
            let push = if tr.origin.is_none() { 1.0 } else if tr.zoom_in { 1.0 + 0.3 * e } else { 1.0 - 0.14 * e };
            for (j, n) in o.nodes.iter().enumerate() {
                if new_keys.contains(n.key.as_str()) {
                    continue;
                }
                ghosts.push((j, Anim { x: ox + (n.x - ox) * push, y: oy + (n.y - oy) * push, a: fade, k: 1.0, e: 1.0 }));
            }
        }
    }
    (anims, ghosts)
}

fn card_anchor(n: &Node, a: Anim, from: (f32, f32)) -> (f32, f32) {
    // Point where the line from `from` meets the card's edge.
    let (dx, dy) = (from.0 - a.x, from.1 - a.y);
    let hw = n.w / 2.0;
    let hh = n.h / 2.0;
    let t = (hw / dx.abs().max(1e-3)).min(hh / dy.abs().max(1e-3)).min(1.0);
    (a.x + dx * t, a.y + dy * t)
}

fn draw_edge(cx: &mut Ctx, parent: &Node, child: &Node, pa: Anim, ca: Anim, a: f32) {
    // Main folders stand on their own: nothing ties them to the folder they are in.
    if parent.depth == 0 || a <= 0.01 || ca.e <= 0.0 {
        return;
    }
    let (x0, y0) = (pa.x, pa.y);
    let (mut x1, mut y1) = (ca.x, ca.y);
    if child.kind == NodeKind::Files {
        (x1, y1) = card_anchor(child, ca, (x0, y0));
    }
    let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt().max(1e-3);
    let (ux, uy) = ((x1 - x0) / len, (y1 - y0) / len);
    // Start at the parent bubble's rim, end at the child's.
    let r0 = parent.r * pa.k;
    let r1 = if child.kind == NodeKind::Files { 0.0 } else { child.r * ca.k };
    if len <= r0 + r1 + 2.0 {
        return;
    }
    let (sx, sy) = (x0 + ux * r0, y0 + uy * r0);
    let (ex, ey) = (x1 - ux * r1, y1 - uy * r1);
    let (ex, ey) = (sx + (ex - sx) * ca.e, sy + (ey - sy) * ca.e);
    let w = if parent.depth <= 1 { 1.7 } else { 1.3 };
    cx.line(sx, sy, ex, ey, w + 2.6, black(0.3 * a));
    let c = rgba(cx.th.accent_light, if parent.depth <= 1 { 0.5 } else { 0.32 } * a);
    cx.line(sx, sy, ex, ey, w, c);
}

#[allow(clippy::too_many_arguments)]
fn draw_node(cx: &mut Ctx, ui: &mut Ui, l: &Layout, i: usize, an: Anim, scene_a: f32, live: bool, hover: Option<&Target>) {
    let n = &l.nodes[i];
    let a = an.a * scene_a;
    if a <= 0.01 {
        return;
    }
    let s = l.scale;
    match n.kind {
        NodeKind::Root => {}
        NodeKind::Dir => {
            let hovered = live && hover == Some(&Target::Node(i));
            let r0 = n.r * if hovered { 1.14 } else { 1.0 };
            let r = r0 * an.k;
            let empty = n.kind == NodeKind::Dir && !n.expanded && n.dir_total + n.file_total == 0;
            if n.depth == 0 {
                cx.circle(an.x, an.y, r + 16.0, rgba(cx.th.accent, 0.07 * a));
                cx.circle(an.x, an.y, r + 8.0, rgba(cx.th.accent, 0.13 * a));
            }
            if n.depth == 1 {
                // A soft glow marks the main folders out from everything else.
                for g in 1..=5 {
                    cx.circle(an.x, an.y, r + g as f32 * 3.2, rgba(cx.th.accent, 0.055 * a));
                }
            }
            {
                // Whole device pixels, so equal bubbles share one sprite.
                let rq = (r0 * cx.s).round() / cx.s;
                let m = rq + 4.0;
                let acc = cx.th.level(n.depth);
                let main = n.depth == 1;
                let (on, light) = (Theme::on(acc), cx.th.accent_light);
                let key = format!("b|{}|{}|{:?}|{}|{main}", (rq * cx.s) as i32, empty, acc, cx.s);
                cx.sprite(key, an.x - m, an.y - m, m * 2.0, m * 2.0, a, an.k, &mut |c: &mut Ctx| {
                    c.circle(m, m + 1.5, rq + 1.5, black(0.25));
                    if empty {
                        c.circle(m, m, rq, black(0.35));
                        c.ring(m, m, rq - 1.0, if main { 2.4 } else { 1.4 }, rgba(if main { acc } else { light }, if main { 1.0 } else { 0.5 }), false);
                    } else {
                        c.bubble(m, m, rq, acc, 1.0);
                        if main {
                            c.ring(m, m, rq, 2.2, white(0.95), false);
                        } else {
                            c.ring(m, m, rq, 1.2, rgba(light, 0.6), false);
                        }
                    }
                    if main {
                        c.folder(m, m, rq * 0.5, if empty { rgba(acc, 0.9) } else { rgba(on, 0.88) });
                    }
                });
            }
            if n.entry.as_ref().is_some_and(|e| e.is_link) {
                cx.ring(an.x, an.y, r + 3.5, 1.2, white(0.55 * a), true);
            }
            if hovered {
                cx.ring(an.x, an.y, r + 3.0, 2.5, white(0.9 * a), false);
            }
            // Count of items inside folders we did not open.
            if n.kind == NodeKind::Dir && !n.expanded && !empty && r >= 11.0 {
                let count = n.dir_total + n.file_total;
                let txt = if count > 999 { "999+".to_string() } else { count.to_string() };
                let px = (r * 0.72).clamp(9.0, 14.0);
                // On a main folder the count sits on the folder mark, in the bubble's colour.
                let on = if n.depth == 1 { cx.th.level(1) } else { Theme::on(cx.th.level(n.depth)) };
                let dy = if n.depth == 1 { r * 0.06 } else { 0.0 };
                cx.text(&txt, an.x, an.y + dy - px * 0.62, px, Style::Bold, rgba(on, 1.0), false, Align::Center, a, None);
            }
            if n.depth == 0 && n.r >= 26.0 {
                // Up arrow in the root bubble: clicking it goes up a level.
                if ui.root.parent().is_some() {
                    let k = r / 34.0;
                    cx.line(an.x, an.y - 8.0 * k, an.x, an.y + 9.0 * k, 2.6 * k, rgba(cx.th.on_accent, a));
                    cx.line(an.x - 7.0 * k, an.y - 1.0 * k, an.x, an.y - 8.0 * k, 2.6 * k, rgba(cx.th.on_accent, a));
                    cx.line(an.x + 7.0 * k, an.y - 1.0 * k, an.x, an.y - 8.0 * k, 2.6 * k, rgba(cx.th.on_accent, a));
                }
            }
            let style = if n.depth <= 1 { Style::Bold } else { Style::Regular };
            let label = cx.fit(&n.name, n.font, style, n.label_w, false);
            let col = if hovered || n.depth <= 1 { white(1.0) } else if n.depth == 2 { white(0.8) } else { white(0.62) };
            cx.text(&label, an.x, an.y + r + 3.0, n.font, style, col, true, Align::Center, a, None);
        }
        NodeKind::MoreDirs(_) => {
            let hovered = live && hover == Some(&Target::Node(i));
            let r = n.r * an.k * if hovered { 1.15 } else { 1.0 };
            cx.circle(an.x, an.y, r, black(0.45 * a));
            cx.ring(an.x, an.y, r, 1.6, rgba(cx.th.accent_light, a), true);
            let px = 11.0 * s.max(0.9);
            cx.text(&n.name, an.x, an.y - px * 0.62, px, Style::Bold, white(0.95), false, Align::Center, a, None);
            if hovered {
                cx.ring(an.x, an.y, r + 3.0, 2.0, white(0.85 * a), false);
            }
        }
        NodeKind::Files => {
            let hovered = live && matches!(hover, Some(Target::CardRow(j, _)) | Some(Target::CardMore(j)) if *j == i);
            // The box's title row shows the hover details, which change too often to keep.
            if an.k > 0.99 && (hovered || (live && n.head > 0.0 && hover.is_some())) {
                draw_card(cx, ui, l, i, an, a, live, hover);
                return;
            }
            // Which thumbnails have arrived is part of what the card looks like.
            let mut sig = 0u64;
            for (k, e) in n.files.iter().enumerate() {
                if ui.thumbs.get(e, Size::Small).is_some() {
                    sig |= 1 << (k % 60);
                }
                sig = sig.wrapping_mul(31).wrapping_add(e.mtime as u64 ^ e.size);
            }
            let m = 18.0;
            let key = format!("c|{}|{}|{}|{}x{}|{}|{sig:x}|{:?}", n.key, cx.s, s, n.w, n.h, n.file_total, cx.th.accent);
            let at = Anim { x: m + n.w / 2.0, y: m + n.h / 2.0, a: 1.0, k: 1.0, e: 1.0 };
            cx.sprite(key, an.x - n.w / 2.0 - m, an.y - n.h / 2.0 - m, n.w + 2.0 * m, n.h + 2.0 * m, a, an.k, &mut |c: &mut Ctx| {
                draw_card(c, ui, l, i, at, 1.0, false, None);
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_card(cx: &mut Ctx, ui: &mut Ui, l: &Layout, i: usize, an: Anim, a: f32, live: bool, hover: Option<&Target>) {
    let n = &l.nodes[i];
    let s = l.scale * n.zoom;
    let mut moved = n.clone();
    moved.x = an.x;
    moved.y = an.y;
    let r = Ui::card_rect(&moved);
    let rad = 11.0 * s;
    cx.shadow(r, rad, a);
    cx.rrect(r, rad, rgba(cx.th.bg, 0.93 * a));
    let more_hover = live && hover == Some(&Target::CardMore(i));
    cx.rrect_stroke(r, rad, 1.0, if more_hover { rgba(cx.th.accent_light, 0.7 * a) } else { white(if n.head > 0.0 { 0.24 } else { 0.13 } * a) });
    let now = now_secs();

    if n.files.is_empty() {
        // Compact chip: just the file count.
        let px = 12.5 * s.max(0.9);
        let txt = format!("{} files ›", n.file_total);
        cx.rrect(Rect::new(r.x + 9.0 * s, r.y + r.h / 2.0 - 6.0 * s, 9.0 * s, 12.0 * s), 2.0 * s, rgba(cx.th.accent_light, 0.85 * a));
        cx.text(&txt, r.x + 24.0 * s, r.y + r.h / 2.0 - px * 0.62, px, Style::Bold, white(0.92), false, Align::Left, a, None);
        return;
    }

    if n.head > 0.0 {
        // Title row: what this box is, or details of whatever is under the pointer.
        let (px, y) = (13.0, r.y + 10.0 * s);
        let more = n.file_total.saturating_sub(n.files.len());
        let mut right = r.right() - 16.0 * s;
        if more > 0 {
            let col = if more_hover { white(1.0) } else { rgba(cx.th.accent_light, 1.0) };
            right -= cx.text(&format!("{more} more ›"), right, y, px, Style::Bold, col, false, Align::Right, a, None) + 16.0;
        }
        let x = r.x + 14.0 * s;
        match ui.status_line.clone().filter(|_| live) {
            Some(st) => {
                let st = cx.fit(&st, px, Style::Regular, right - x, true);
                cx.text(&st, x, y, px, Style::Regular, white(0.92), false, Align::Left, a, None);
            }
            None => {
                let w = cx.text("Not in a folder", x, y, px, Style::Bold, white(0.95), false, Align::Left, a, None);
                let t = format!("{} file{}", n.file_total, if n.file_total == 1 { "" } else { "s" });
                cx.text(&t, x + w + 10.0, y, px, Style::Regular, white(0.5), false, Align::Left, a, None);
            }
        }
        cx.line(r.x + 12.0 * s, r.y + n.head * s + 3.0 * s, r.right() - 12.0 * s, r.y + n.head * s + 3.0 * s, 1.0, white(0.1 * a));
    }

    let row_px = 12.5 * s.max(0.92);
    let age_px = 11.0 * s.max(0.92);
    for (ri, e) in n.files.iter().enumerate() {
        let rr = Ui::card_row_rect(&moved, ri, l.scale);
        if live && hover == Some(&Target::CardRow(i, ri)) {
            cx.rrect(rr, 7.0 * s, white(0.10 * a));
        }
        let th = rr.h - 6.0 * s;
        let tr = Rect::new(rr.x + 3.0 * s, rr.y + 3.0 * s, th, th);
        match ui.thumbs.get(e, Size::Small) {
            Some(Thumb::Image(p)) => {
                cx.image(&p, tr, 5.0 * s, a, true, None);
            }
            _ => cx.kind_tile(e, tr, 5.0 * s, a, None),
        }
        let age = ui::age(now, e.mtime);
        let age_w = cx.fonts.measure(&age, age_px, Style::Regular);
        let name_x = tr.right() + 8.0 * s;
        let name_w = rr.right() - name_x - age_w - 12.0 * s;
        let name = cx.fit(&e.name, row_px, Style::Regular, name_w, true);
        cx.text(&name, name_x, rr.y + rr.h / 2.0 - row_px * 0.62, row_px, Style::Regular, white(0.95), false, Align::Left, a, None);
        cx.text(&age, rr.right() - 6.0 * s, rr.y + rr.h / 2.0 - age_px * 0.62, age_px, Style::Regular, white(0.5), false, Align::Right, a, None);
    }
    let more = n.file_total.saturating_sub(n.files.len());
    if more > 0 && n.head == 0.0 {
        let fr = Ui::card_foot_rect(&moved, l.scale);
        cx.line(r.x + 10.0 * s, fr.y, r.right() - 10.0 * s, fr.y, 1.0, white(0.09 * a));
        let px = 12.0 * s.max(0.92);
        let txt = format!("{more} more ›");
        let col = if more_hover { white(1.0) } else { rgba(cx.th.accent_light, 1.0) };
        cx.text(&txt, r.x + r.w / 2.0, fr.y + fr.h / 2.0 - px * 0.6, px, Style::Bold, col, false, Align::Center, a, None);
    }
    let _ = CardDims::ROW;
}

fn draw_chrome(cx: &mut Ctx, ui: &Ui, a: f32) {
    // Breadcrumb (the search bar takes its place while searching).
    if !ui.crumbs.is_empty() && ui.search.is_none() {
        cx.rrect(ui.crumb_rect, 17.0, rgba(cx.th.bg, 0.72 * a));
        let n = ui.crumbs.len();
        for (i, c) in ui.crumbs.iter().enumerate() {
            if ui.hover == Some(Target::Crumb(i)) {
                cx.rrect(c.rect, 13.0, white(0.12 * a));
            }
            let col = if i + 1 == n { white(1.0) } else { white(0.7) };
            cx.text(&c.label, c.rect.x + c.rect.w / 2.0, c.rect.y + 6.5, 14.0, Style::Bold, col, false, Align::Center, a, None);
            if i + 1 < n {
                cx.text("›", c.rect.right() + 11.0, c.rect.y + 5.5, 15.0, Style::Regular, white(0.45), false, Align::Center, a, None);
            }
        }
    }

    // Status line above the dock.
    // (the loose-files box shows it in its title row instead, unless it has stepped aside).
    let in_box = ui.search.is_none() && ui.panel.is_none() && ui.loose_box().is_some();
    if let Some(st) = ui.status().filter(|_| !in_box) {
        let px = 13.0;
        let txt = cx.fit(&st, px, Style::Regular, ui.w * 0.8, true);
        let w = cx.fonts.measure(&txt, px, Style::Regular) + 28.0;
        let r = Rect::new(ui.w / 2.0 - w / 2.0, ui.dock_rect.y - 40.0, w, 30.0);
        cx.rrect(r, 15.0, rgba(cx.th.bg, 0.78 * a));
        cx.text(&txt, ui.w / 2.0, r.y + 7.0, px, Style::Regular, white(0.92), false, Align::Center, a, None);
    }

    // Dock.
    let d = ui.dock_rect;
    cx.shadow(d, 22.0, a);
    cx.rrect(d, 22.0, rgba(cx.th.bg, 0.82 * a));
    cx.rrect_stroke(d, 22.0, 1.0, white(0.1 * a));
    for (i, it) in ui.dock.iter().enumerate() {
        if it.sep {
            cx.line(it.rect.x - 7.0, d.y + 12.0, it.rect.x - 7.0, d.bottom() - 12.0, 1.0, white(0.16 * a));
        }
        let hovered = ui.hover == Some(Target::Dock(i));
        if it.active {
            cx.rrect(it.rect, 16.0, rgba(cx.th.accent, 0.32 * a));
        }
        if hovered {
            cx.rrect(it.rect, 16.0, white(0.12 * a));
        }
        let ca = if it.enabled { 0.95 } else { 0.32 };
        cx.icon(it.icon, it.rect.x + 11.0, it.rect.y + it.rect.h / 2.0 - 10.0, white(ca * a));
        if !it.label.is_empty() {
            cx.text(&it.label, it.rect.x + 37.0, it.rect.y + it.rect.h / 2.0 - 8.5, 13.5, Style::Regular, white(ca), false, Align::Left, a, None);
        }
    }
}

fn clip_mask(cache: &mut Option<(u32, u32, [i32; 4], Mask)>, w: u32, h: u32, r: SkRect) -> Option<&Mask> {
    let key = [r.x() as i32, r.y() as i32, r.width() as i32, r.height() as i32];
    let fresh = !matches!(cache, Some((cw, ch, k, _)) if *cw == w && *ch == h && *k == key);
    if fresh {
        let mut m = Mask::new(w, h)?;
        let p = PathBuilder::from_rect(r);
        m.fill_path(&p, FillRule::Winding, false, Transform::identity());
        *cache = Some((w, h, key, m));
    }
    cache.as_ref().map(|c| &c.3)
}

fn draw_panel(cx: &mut Ctx, ui: &mut Ui, now: Instant, mask_cache: &mut Option<(u32, u32, [i32; 4], Mask)>) {
    let Some(p) = ui.panel.as_ref() else { return };
    let t = ease_out_cubic(p.progress(now));
    if t <= 0.01 {
        return;
    }
    let r = p.from.lerp(&p.to, t);
    let a = t.min(1.0);
    cx.shadow(r, 16.0, a);
    cx.rrect(r, 16.0, rgba(cx.th.bg, 0.94 * a.max(0.85)));
    cx.rrect_stroke(r, 16.0, 1.0, white(0.13 * a));
    let ca = ((t - 0.45) / 0.55).clamp(0.0, 1.0);
    if ca <= 0.0 {
        return;
    }
    let to = p.to;
    let title = cx.fit(&p.title, 19.0, Style::Bold, to.w - 330.0, false);
    cx.text(&title, to.x + 24.0, to.y + 14.0, 19.0, Style::Bold, white(1.0), false, Align::Left, ca, None);
    let what = if p.folders { "folders" } else { "files" };
    let fr = p.filter_rect();
    cx.rrect(fr, 10.0, white(0.07 * ca));
    cx.rrect_stroke(fr, 10.0, 1.2, if p.filter.is_empty() { white(0.16 * ca) } else { rgba(cx.th.accent, 0.9 * ca) });
    magnifier(cx, fr.x + 18.0, fr.y + fr.h / 2.0, white(0.6 * ca));
    if p.filter.is_empty() {
        cx.text("Type to filter", fr.x + 36.0, fr.y + 8.5, 13.5, Style::Regular, white(0.42), false, Align::Left, ca, None);
    } else {
        let shown = cx.fit(&p.filter, 14.0, Style::Bold, fr.w - 60.0, false);
        let tw = cx.text(&shown, fr.x + 36.0, fr.y + 8.0, 14.0, Style::Bold, white(1.0), false, Align::Left, ca, None);
        cx.line(fr.x + 38.0 + tw, fr.y + 8.0, fr.x + 38.0 + tw, fr.y + fr.h - 8.0, 1.6, rgba(cx.th.accent_light, ca));
    }
    let count = if p.filter.is_empty() { p.files.len().to_string() } else { format!("{} of {}", p.files.len(), p.all.len()) };
    let sub = format!("{count} {what} · sorted by {}", match p.sort { Sort::Modified => "date modified", Sort::Name => "name", Sort::Size => "size" });
    cx.text(&sub, to.x + 24.0, to.y + 40.0, 12.5, Style::Regular, white(0.55), false, Align::Left, ca, None);
    for (sort, sr) in p.sort_rects() {
        let label = match sort { Sort::Modified => "Modified", Sort::Name => "Name", Sort::Size => "Size" };
        if p.sort == sort {
            cx.rrect(sr, 15.0, rgba(cx.th.accent, 0.38 * ca));
        } else if ui.hover == Some(Target::PanelSort(sort)) {
            cx.rrect(sr, 15.0, white(0.1 * ca));
        }
        cx.text(label, sr.x + sr.w / 2.0, sr.y + 7.5, 13.0, Style::Regular, white(0.92), false, Align::Center, ca, None);
    }
    let cr = p.close_rect();
    if ui.hover == Some(Target::PanelClose) {
        cx.rrect(cr, 15.0, white(0.12 * ca));
    }
    cx.icon(Icon::Close, cr.x + 5.0, cr.y + 5.0, white(0.9 * ca));

    let lr = p.list_rect();
    let (pw, ph) = (cx.pm.width(), cx.pm.height());
    let Some(dev) = cx.dev(lr) else { return };
    let mask_owned = clip_mask(mask_cache, pw, ph, dev).cloned();
    let mask = mask_owned.as_ref();
    let first = (p.scroll / PANEL_ROW).floor().max(0.0) as usize;
    let last = (((p.scroll + lr.h) / PANEL_ROW).ceil() as usize).min(p.files.len());
    let now_s = now_secs();
    let files: Vec<(usize, Entry)> = (first..last).map(|i| (i, p.files[i].clone())).collect();
    let scroll = p.scroll;
    let maxs = p.max_scroll();
    let nfiles = p.files.len();
    for (i, e) in files {
        let y = lr.y + i as f32 * PANEL_ROW - scroll;
        let row = Rect::new(lr.x + 8.0, y + 2.0, lr.w - 16.0, PANEL_ROW - 4.0);
        let selected = ui.preview.as_ref().is_some_and(|pv| !pv.closing && pv.entry.path == e.path);
        if selected {
            cx.rrect(row, 9.0, rgba(cx.th.accent, 0.28 * ca));
        } else if ui.hover == Some(Target::PanelRow(i)) {
            cx.rrect(row, 9.0, white(0.08 * ca));
        }
        let tr = Rect::new(row.x + 8.0, row.y + 4.0, row.h - 8.0, row.h - 8.0);
        if e.is_dir {
            cx.rrect(tr, 6.0, rgba(cx.th.accent, 0.9 * ca));
            cx.icon(Icon::Folder, tr.x + tr.w / 2.0 - 10.0, tr.y + tr.h / 2.0 - 10.0, white(0.95 * ca));
        } else {
            match ui.thumbs.get(&e, Size::Small) {
                Some(Thumb::Image(pix)) => {
                    cx.image(&pix, tr, 6.0, ca, true, mask);
                }
                _ => cx.kind_tile(&e, tr, 6.0, ca, mask),
            }
        }
        let date = ui::date_time(e.mtime, now_s);
        let size = if e.is_dir { String::new() } else { ui::human_size(e.size) };
        let date_x = row.right() - 12.0;
        let size_x = row.right() - 170.0;
        let name_w = size_x - 90.0 - (tr.right() + 12.0);
        let name = cx.fit(&e.name, 14.0, Style::Regular, name_w, true);
        let ty = row.y + row.h / 2.0 - 8.7;
        cx.text(&name, tr.right() + 12.0, ty, 14.0, Style::Regular, white(0.96), false, Align::Left, ca, mask);
        cx.text(&size, size_x, ty + 0.8, 12.5, Style::Regular, white(0.55), false, Align::Right, ca, mask);
        cx.text(&date, date_x, ty + 0.8, 12.5, Style::Regular, white(0.6), false, Align::Right, ca, mask);
    }
    if maxs > 0.0 {
        let track = lr.h - 8.0;
        let bar = (lr.h / (nfiles as f32 * PANEL_ROW) * track).max(28.0);
        let y = lr.y + 4.0 + (track - bar) * (scroll / maxs);
        cx.rrect(Rect::new(lr.right() - 6.0, y, 3.5, bar), 2.0, white(0.3 * ca));
    }
}

fn draw_preview(cx: &mut Ctx, ui: &mut Ui, now: Instant, mask_cache: &mut Option<(u32, u32, [i32; 4], Mask)>) {
    let Some(p) = ui.preview.as_ref() else { return };
    let t = p.progress(now);
    let te = if p.closing { ease_out_cubic(t) } else { ease_out_back(t) };
    if t <= 0.01 {
        return;
    }
    let r = p.from.lerp(&p.to, te);
    let a = ease_out_cubic(t);
    cx.shadow(r, 16.0, a);
    cx.rrect(r, 16.0, rgba(cx.th.bg, 0.95 * a));
    cx.rrect_stroke(r, 16.0, 1.0, white(0.14 * a));
    let ca = ((t - 0.5) / 0.5).clamp(0.0, 1.0);
    if ca <= 0.0 {
        return;
    }
    let e = p.entry.clone();
    let ir = p.image_rect();
    let to = p.to;
    let (or, fr) = (p.open_rect(), p.folder_rect());
    cx.rrect(ir, 11.0, black(0.35 * ca));
    match ui.thumbs.get(&e, Size::Large) {
        Some(Thumb::Image(pix)) => {
            cx.image(&pix, ir, 10.0, ca, false, None);
        }
        Some(Thumb::Text(lines)) => {
            let (pw, ph) = (cx.pm.width(), cx.pm.height());
            if let Some(dev) = cx.dev(ir) {
                let m = clip_mask(mask_cache, pw, ph, dev).cloned();
                let lh = 15.5;
                for (k, line) in lines.iter().enumerate() {
                    let y = ir.y + 10.0 + k as f32 * lh;
                    if y > ir.bottom() - 4.0 {
                        break;
                    }
                    if line.trim().is_empty() {
                        continue;
                    }
                    cx.text(line, ir.x + 12.0, y, 11.5, Style::Mono, white(0.82), false, Align::Left, ca, m.as_ref());
                }
            }
        }
        other => {
            let side = 120.0;
            let tile = Rect::new(ir.x + ir.w / 2.0 - side / 2.0, ir.y + ir.h / 2.0 - side / 2.0 - 8.0, side, side);
            cx.kind_tile(&e, tile, 20.0, ca, None);
            if other.is_none() {
                cx.text("loading…", ir.x + ir.w / 2.0, tile.bottom() + 12.0, 12.0, Style::Regular, white(0.5), false, Align::Center, ca, None);
            }
        }
    }
    let x = to.x + 18.0;
    let mut y = ir.bottom() + 14.0;
    let name = cx.fit(&e.name, 16.5, Style::Bold, to.w - 36.0, true);
    cx.text(&name, x, y, 16.5, Style::Bold, white(1.0), false, Align::Left, ca, None);
    y += 26.0;
    let now_s = now_secs();
    let info = format!("{}  ·  {}  ·  modified {}", kind_name(&e), ui::human_size(e.size), ui::date_time(e.mtime, now_s));
    let info = cx.fit(&info, 12.5, Style::Regular, to.w - 36.0, false);
    cx.text(&info, x, y, 12.5, Style::Regular, white(0.65), false, Align::Left, ca, None);
    y += 21.0;
    let dir = e.path.parent().map(|d| d.display().to_string()).unwrap_or_default();
    let dir = dir.replacen(&crate::places::home().display().to_string(), "~", 1);
    let dir = cx.fit(&dir, 12.0, Style::Regular, to.w - 36.0, true);
    cx.text(&dir, x, y, 12.0, Style::Regular, white(0.45), false, Align::Left, ca, None);

    let oh = ui.hover == Some(Target::PreviewOpen);
    let fh = ui.hover == Some(Target::PreviewFolder);
    cx.rrect(or, 18.0, rgba(cx.th.accent, if oh { 1.0 } else { 0.85 } * ca));
    cx.text("Open", or.x + or.w / 2.0, or.y + 9.0, 14.0, Style::Bold, rgba(cx.th.on_accent, 1.0), false, Align::Center, ca, None);
    cx.rrect(fr, 18.0, white(if fh { 0.16 } else { 0.08 } * ca));
    cx.text("Show in folder", fr.x + fr.w / 2.0, fr.y + 9.5, 13.0, Style::Regular, white(0.9), false, Align::Center, ca, None);
}

fn kind_name(e: &Entry) -> String {
    let ext = ext_label(e);
    let k = match e.kind {
        Kind::Image => "image",
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Pdf => "document",
        Kind::Doc => "document",
        Kind::Sheet => "spreadsheet",
        Kind::Slides => "presentation",
        Kind::Archive => "archive",
        Kind::Code => "source",
        Kind::Text => "text",
        Kind::Exec => "program",
        Kind::DiskImage => "disk image",
        _ => "file",
    };
    if ext == "FILE" { k.to_string() } else { format!("{ext} {k}") }
}
