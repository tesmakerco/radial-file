//! The soft dark halo behind everything drawn, so the explorer reads over
//! whatever is on screen. Shapes are stamped into a coarse field, blurred,
//! and scaled up smoothly; the darkness tapers to nothing away from them.

/// Logical pixels per field cell.
const CELL: f32 = 4.0;
/// Box-blur radius in cells, applied three times (close to a Gaussian).
const BLUR: usize = 5;

#[derive(Default)]
pub struct Mist {
    gw: usize,
    gh: usize,
    lw: f32,
    lh: f32,
    field: Vec<f32>,
    tmp: Vec<f32>,
    row: Vec<f32>,
    xs: Vec<(u32, f32)>,
    cache: Option<(u64, u32, u32, Vec<u8>)>,
}

impl Mist {
    /// Start a new field for a screen of `w` x `h` logical pixels.
    pub fn begin(&mut self, w: f32, h: f32) {
        (self.lw, self.lh) = (w, h);
        self.gw = (w / CELL).ceil() as usize + 1;
        self.gh = (h / CELL).ceil() as usize + 1;
        self.field.clear();
        self.field.resize(self.gw * self.gh, 0.0);
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, v: f32) {
        if v <= 0.0 || w <= 0.0 || h <= 0.0 || self.gw == 0 {
            return;
        }
        let x0 = ((x / CELL).floor().max(0.0) as usize).min(self.gw);
        let y0 = ((y / CELL).floor().max(0.0) as usize).min(self.gh);
        let x1 = (((x + w) / CELL).ceil().max(0.0) as usize).min(self.gw);
        let y1 = (((y + h) / CELL).ceil().max(0.0) as usize).min(self.gh);
        for gy in y0..y1 {
            for c in &mut self.field[gy * self.gw + x0..gy * self.gw + x1] {
                *c = c.max(v);
            }
        }
    }

    pub fn circle(&mut self, x: f32, y: f32, r: f32, v: f32) {
        if v <= 0.0 || r <= 0.0 || self.gw == 0 {
            return;
        }
        let (cx, cy, cr) = (x / CELL, y / CELL, r / CELL);
        let y0 = ((cy - cr).floor().max(0.0) as usize).min(self.gh);
        let y1 = (((cy + cr).ceil() + 1.0).max(0.0) as usize).min(self.gh);
        for gy in y0..y1 {
            let dy = gy as f32 + 0.5 - cy;
            let half = (cr * cr - dy * dy).max(0.0).sqrt();
            if half <= 0.0 {
                continue;
            }
            let x0 = ((cx - half).floor().max(0.0) as usize).min(self.gw);
            let x1 = (((cx + half).ceil()).max(0.0) as usize).min(self.gw);
            for c in &mut self.field[gy * self.gw + x0..gy * self.gw + x1] {
                *c = c.max(v);
            }
        }
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, v: f32) {
        let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        let n = (len / (w * 0.4).max(2.0)).ceil().max(1.0) as usize;
        for k in 0..=n {
            let t = k as f32 / n as f32;
            self.circle(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, w / 2.0, v);
        }
    }

    fn blur(&mut self) {
        let (gw, gh) = (self.gw, self.gh);
        self.tmp.resize(gw * gh, 0.0);
        let norm = 1.0 / (2 * BLUR + 1) as f32;
        for _ in 0..3 {
            for y in 0..gh {
                let src = &self.field[y * gw..(y + 1) * gw];
                let dst = &mut self.tmp[y * gw..(y + 1) * gw];
                let mut sum: f32 = src.iter().take(BLUR + 1).sum();
                for x in 0..gw {
                    dst[x] = sum * norm;
                    if x + BLUR + 1 < gw {
                        sum += src[x + BLUR + 1];
                    }
                    if x >= BLUR {
                        sum -= src[x - BLUR];
                    }
                }
            }
            for x in 0..gw {
                let mut sum = 0.0;
                for y in 0..(BLUR + 1).min(gh) {
                    sum += self.tmp[y * gw + x];
                }
                for y in 0..gh {
                    self.field[y * gw + x] = sum * norm;
                    if y + BLUR + 1 < gh {
                        sum += self.tmp[(y + BLUR + 1) * gw + x];
                    }
                    if y >= BLUR {
                        sum -= self.tmp[(y - BLUR) * gw + x];
                    }
                }
            }
        }
    }

    /// Blur the field and write it over the whole RGBA buffer `data`
    /// (`bw` x `bh` device pixels) as premultiplied black. `lo` pulls the
    /// halo in tight (0 = full reach); `max_a` is its darkest; `floor` is
    /// the darkness everywhere.
    pub fn paint(&mut self, data: &mut [u8], bw: u32, bh: u32, lo: f32, max_a: f32, floor: f32, keep: bool) {
        if self.gw < 2 || self.gh < 2 || data.len() < (bw * bh * 4) as usize {
            return;
        }
        self.blur();
        let mut hash = 0xcbf29ce484222325u64;
        for c in &mut self.field {
            let t = ((*c - lo) / 0.42).clamp(0.0, 1.0);
            let v = t * t * (3.0 - 2.0 * t);
            *c = ((floor + (max_a - floor).max(0.0) * v) * 255.0).clamp(0.0, 255.0);
            hash = (hash ^ (*c * 8.0) as u64).wrapping_mul(0x100000001b3);
        }
        if let Some((h, w0, h0, bytes)) = &self.cache {
            if *h == hash && *w0 == bw && *h0 == bh {
                data[..bytes.len()].copy_from_slice(bytes);
                return;
            }
        }
        let (gw, gh) = (self.gw, self.gh);
        let (sx, sy) = (self.lw / bw as f32 / CELL, self.lh / bh as f32 / CELL);
        self.xs.clear();
        for dx in 0..bw {
            let fx = ((dx as f32 + 0.5) * sx - 0.5).clamp(0.0, gw as f32 - 1.001);
            self.xs.push((fx as u32, fx.fract()));
        }
        self.row.resize(gw, 0.0);
        for (dy, line) in data.chunks_exact_mut(bw as usize * 4).take(bh as usize).enumerate() {
            let fy = ((dy as f32 + 0.5) * sy - 0.5).clamp(0.0, gh as f32 - 1.001);
            let (r0, wy) = (fy as usize, fy.fract());
            let (a, b) = (&self.field[r0 * gw..(r0 + 1) * gw], &self.field[(r0 + 1) * gw..(r0 + 2) * gw]);
            for ((o, p), q) in self.row.iter_mut().zip(a).zip(b) {
                *o = p + (q - p) * wy;
            }
            for (px, &(i, w)) in line.chunks_exact_mut(4).zip(&self.xs) {
                let (p, q) = (self.row[i as usize], self.row[i as usize + 1]);
                px.copy_from_slice(&[0, 0, 0, (p + (q - p) * w + 0.5) as u8]);
            }
        }
        if keep {
            let n = (bw * bh * 4) as usize;
            self.cache = Some((hash, bw, bh, data[..n].to_vec()));
        }
    }
}
