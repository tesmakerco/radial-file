//! Bubble layout.
//!
//! The folder you are in is named in the breadcrumb, not drawn. Its
//! subfolders are large bubbles, each in its own patch of the screen, in
//! reading order. Each folder we open gets its recent-files card and its
//! subfolders in a tight branch right beside it, inside its own patch, so
//! neighbouring branches never tangle.
//!
//! How deep to go is a fitting problem. The screen's size decides how many
//! patches there are and how big they are. Folders are opened most promising
//! first (recently touched, well-known, not build junk); every item goes in
//! the free spot nearest its parent and nothing may overlap anything already
//! placed. A bigger screen has more free spots, so more opens, and deeper.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::scan::{is_noise_dir, now_secs, Entry, Listing, Scanner};

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Logical surface size.
    pub w: f32,
    pub h: f32,
    /// Space reserved at the top (breadcrumb) and bottom (dock).
    pub top: f32,
    pub bottom: f32,
    pub hidden: bool,
    pub max_depth: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    Root,
    Dir,
    /// "+N" bubble for subfolders that did not fit.
    MoreDirs(usize),
    /// Card with a folder's most recent files.
    Files,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    /// Stable identity across layouts, for transitions.
    pub key: String,
    /// The folder this node stands for (for MoreDirs/Files: the owning folder).
    pub path: PathBuf,
    pub name: String,
    pub entry: Option<Entry>,
    pub depth: usize,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub listing: Option<Arc<Listing>>,
    /// Files card: rows shown (most recent first) and the folder's file count.
    pub files: Vec<Entry>,
    pub file_total: usize,
    pub dir_total: usize,
    pub expanded: bool,
    pub x: f32,
    pub y: f32,
    /// Bubble radius.
    pub r: f32,
    /// Card size.
    pub w: f32,
    pub h: f32,
    /// Font size for the label (logical px).
    pub font: f32,
    /// Max label width (logical px).
    pub label_w: f32,
    /// A main folder's own patch of the screen: x0, y0, x1, y1.
    pub cell: [f32; 4],
    /// Cards only: drawn this much larger than the rest (the loose-files card).
    pub zoom: f32,
    /// Cards only: columns of files, filled left to right (the loose-files box has several).
    pub cols: usize,
    /// Cards only: height of a title row above the files (0 = none).
    pub head: f32,
}

pub struct Layout {
    pub nodes: Vec<Node>,
    pub cx: f32,
    pub cy: f32,
    pub scale: f32,
    pub depth: usize,
    pub score: f64,
    /// Columns of main folders.
    pub cols: usize,
    /// Main folders that did not fit on the ring.
    pub overflow: usize,
}

/// Card geometry for a given row count at a given item scale.
pub struct CardDims;
impl CardDims {
    pub const ROW: f32 = 30.0;
    pub const PAD: f32 = 7.0;
    pub const FOOT: f32 = 24.0;
    pub const HEAD: f32 = 30.0;
    pub fn width(depth: usize, s: f32) -> f32 {
        (if depth <= 1 { 190.0 } else { 172.0 }) * s
    }
    pub fn height(rows: usize, more: bool, s: f32) -> f32 {
        if rows == 0 {
            return 30.0 * s;
        }
        (Self::PAD * 2.0 + rows as f32 * Self::ROW + if more { Self::FOOT } else { 0.0 }) * s
    }
}

fn bubble_base(depth: usize) -> f32 {
    [36.0, 38.0, 15.0, 8.5, 8.0, 8.0][depth.min(5)]
}
fn label_font(depth: usize) -> f32 {
    [17.0, 20.0, 13.0, 11.5, 11.5, 11.5][depth.min(5)]
}
fn label_max(depth: usize) -> f32 {
    [220.0, 138.0, 92.0, 86.0, 80.0, 80.0][depth.min(5)]
}

#[derive(Clone, Copy, Debug)]
struct Box2 {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Box2 {
    fn hits(&self, o: &Box2, pad: f32) -> bool {
        self.x0 < o.x1 + pad && o.x0 < self.x1 + pad && self.y0 < o.y1 + pad && o.y0 < self.y1 + pad
    }
    fn inside(&self, o: &Box2) -> bool {
        self.x0 >= o.x0 && self.y0 >= o.y0 && self.x1 <= o.x1 && self.y1 <= o.y1
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x > self.x0 && x < self.x1 && y > self.y0 && y < self.y1
    }
}

#[derive(PartialEq)]
struct Cand(f64, usize);
impl Eq for Cand {}
impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Cand {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.partial_cmp(&o.0).unwrap_or(Ordering::Equal).then(o.1.cmp(&self.1))
    }
}

fn blank(kind: NodeKind, key: String, path: PathBuf, name: String, depth: usize, parent: Option<usize>) -> Node {
    Node {
        kind,
        key,
        path,
        name,
        entry: None,
        depth,
        parent,
        children: vec![],
        listing: None,
        files: vec![],
        file_total: 0,
        dir_total: 0,
        expanded: false,
        x: 0.0,
        y: 0.0,
        r: 0.0,
        w: 0.0,
        h: 0.0,
        font: 0.0,
        label_w: 0.0,
        cell: [0.0; 4],
        zoom: 1.0,
        cols: 1,
        head: 0.0,
    }
}

const KNOWN: &[&str] = &["Downloads", "Documents", "Desktop", "Pictures", "Videos", "Music", "projects", "Projects"];

struct Builder<'a> {
    scanner: &'a Scanner,
    hidden: bool,
    home: PathBuf,
    now: i64,
    scale: f32,
    max_depth: usize,
    bounds: Box2,
    cx: f32,
    cy: f32,
    nodes: Vec<Node>,
    /// Footprint of every placed node, same index as `nodes`.
    boxes: Vec<Box2>,
    /// Each node's patch of the screen. A main folder's whole branch stays
    /// inside its patch, so neighbouring branches never tangle.
    patch: Vec<Box2>,
}

impl<'a> Builder<'a> {
    fn dir_score(&self, e: &Entry, depth: usize, parent: &Path) -> f64 {
        let age_days = ((self.now - e.mtime).max(0) as f64) / 86400.0;
        let recency = 1.0 / (1.0 + age_days / 10.0);
        let mut s = (0.3 + recency) * 0.6f64.powi(depth as i32);
        if parent == self.home && KNOWN.contains(&e.name.as_str()) {
            s *= 1.4;
        }
        s
    }

    fn radius(&self, depth: usize, count: usize) -> f32 {
        let k = 0.8 + 0.3 * ((1.0 + count as f32).ln() / 151.0f32.ln()).min(1.0);
        bubble_base(depth) * k * self.scale
    }

    /// Footprint of a labelled bubble centred at (x, y).
    fn dir_box(&self, x: f32, y: f32, r: f32, name: &str, depth: usize) -> Box2 {
        let font = label_font(depth) * self.scale.max(0.9);
        let text = (name.chars().count() as f32 * font * 0.58).min(label_max(depth) * self.scale);
        let hw = (text / 2.0).max(r) + 3.0;
        Box2 { x0: x - hw, y0: y - r - 3.0, x1: x + hw, y1: y + r + font + 9.0 }
    }

    fn card_box(x: f32, y: f32, w: f32, h: f32) -> Box2 {
        Box2 { x0: x - w / 2.0, y0: y - h / 2.0, x1: x + w / 2.0, y1: y + h / 2.0 }
    }

    fn free(&self, b: &Box2, pad: f32, from: (f32, f32), parent: usize) -> bool {
        if !b.inside(&self.bounds) {
            return false;
        }
        if !b.inside(&self.patch[parent]) {
            return false;
        }
        if self.boxes.iter().any(|o| b.hits(o, pad)) {
            return false;
        }
        // The line back to the parent must not run under another item.
        let (tx, ty) = ((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
        for t in [0.15f32, 0.3, 0.45, 0.6, 0.75, 0.9] {
            let (mx, my) = (from.0 + (tx - from.0) * t, from.1 + (ty - from.1) * t);
            // Passing behind the end of a neighbour's label is fine; passing
            // behind its bubble or the middle of a card is not.
            let lab = 20.0 * self.scale;
            let core = |o: &Box2| {
                let inset = (o.x1 - o.x0) * 0.2;
                mx > o.x0 + inset && mx < o.x1 - inset && my > o.y0 && my < (o.y1 - lab).max(o.y0 + 6.0)
            };
            if !b.contains(mx, my) && self.boxes.iter().enumerate().any(|(j, o)| j != parent && core(o)) {
                return false;
            }
        }
        true
    }

    /// Spots in a fan beside `parent`, nearest first. `dir` is the unit
    /// direction the branch grows in.
    fn spots(&self, parent: usize, dir: (f32, f32), reach: f32) -> Vec<(f32, f32)> {
        let p = &self.nodes[parent];
        let (nx, ny) = (-dir.1, dir.0);
        let step = 13.0 * self.scale;
        let mut out: Vec<(f32, f32, f32)> = Vec::new();
        let mut dist = p.r + 20.0 * self.scale;
        while dist <= reach {
            let lat_max = dist * 1.1 + 40.0 * self.scale;
            let mut lat = 0.0;
            while lat <= lat_max {
                for sign in [1.0f32, -1.0] {
                    if lat == 0.0 && sign < 0.0 {
                        continue;
                    }
                    let l = lat * sign;
                    let (x, y) = (p.x + dir.0 * dist + nx * l, p.y + dir.1 * dist + ny * l);
                    // Straight ahead is cheapest; sideways costs more, so branches stay narrow.
                    out.push((dist + lat * 0.8, x, y));
                }
                lat += step;
            }
            dist += step;
        }
        out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
        out.into_iter().map(|(_, x, y)| (x, y)).collect()
    }

    /// Open up folder node `i`: place its files card and subfolders beside it.
    fn expand(&mut self, i: usize) -> bool {
        let depth = self.nodes[i].depth;
        let cd = depth + 1;
        if cd > self.max_depth {
            return false;
        }
        let listing = self.scanner.get(&self.nodes[i].path);
        let path = self.nodes[i].path.clone();
        let mut dirs: Vec<&Entry> = listing.dirs(self.hidden).collect();
        let mut files: Vec<&Entry> = listing.files(self.hidden).collect();
        if dirs.is_empty() && files.is_empty() {
            return false;
        }
        dirs.sort_by(|a, b| {
            self.dir_score(b, cd, &path).partial_cmp(&self.dir_score(a, cd, &path)).unwrap_or(Ordering::Equal)
        });
        files.sort_by(|a, b| b.mtime.cmp(&a.mtime));
        let (nd, nf) = (dirs.len(), files.len());
        let s = self.scale;

        // Grow away from the centre (or onward from the grandparent).
        let (px, py) = (self.nodes[i].x, self.nodes[i].y);
        let (ox, oy) = match self.nodes[i].parent {
            Some(g) => (self.nodes[g].x, self.nodes[g].y),
            None => (self.cx, self.cy),
        };
        // Main folders branch to the right; deeper ones keep heading the way
        // they left their parent.
        let (dx, dy) = if depth == 1 { (1.0, 0.0) } else { (px - ox, py - oy) };
        let len = (dx * dx + dy * dy).sqrt().max(1e-3);
        let dir = (dx / len, dy / len);
        let reach = if depth == 1 { 250.0 * s } else { 150.0 * s };
        let spots = self.spots(i, dir, reach);
        let pad = 7.0 * s;
        let base = self.nodes.len();
        let mut kids: Vec<Node> = Vec::new();

        // The files card goes first, so it gets the spot nearest the folder.
        // Only main folders list their files; deeper levels are bubbles only.
        if nf > 0 && depth == 1 {
            let k_min = if depth == 1 { 0 } else { 1 };
            // A handful of files is listed whole; a big folder shows its newest few.
            let k_max = if depth == 1 { if nf <= 6 { nf } else { 3 } } else { nf.min(2) };
            'rows: for k in (k_min..=k_max).rev() {
                let mut w = if k == 0 { 112.0 * s } else { CardDims::width(cd, s) };
                let h = CardDims::height(k, nf > k, s);
                // A main folder's card belongs directly to its right, clear of
                // its label and top-aligned with its patch (narrowed a little if
                // the patch is tight); anywhere else is a fallback.
                let mut first: Vec<(f32, f32)> = Vec::new();
                if depth == 1 {
                    let own = self.boxes[i];
                    let left = own.x1 + 10.0 * s;
                    let room = self.patch[i].x1 - 4.0 - left;
                    if k > 0 && room < w && room >= 136.0 * s {
                        w = room;
                    }
                    // Top-aligned, or nudged down if the row above pokes into this patch.
                    for dy in [0.0, 12.0, 24.0] {
                        first.push((left + w / 2.0, self.patch[i].y0 + 4.0 + dy * s + h / 2.0));
                    }
                }
                for &(x, y) in first.iter().chain(&spots) {
                    let b = Self::card_box(x, y, w, h);
                    if self.free(&b, pad, (px, py), i) {
                        let mut n = blank(NodeKind::Files, format!("f:{}", path.display()), path.clone(), String::new(), cd, Some(i));
                        n.files = files[..k].iter().map(|e| (*e).clone()).collect();
                        n.file_total = nf;
                        (n.x, n.y, n.w, n.h) = (x, y, w, h);
                        self.boxes.push(b);
                        kids.push(n);
                        break 'rows;
                    }
                }
            }
        }

        let cap = if depth == 1 { if nd <= 8 { nd } else { 6 } } else { 4 };
        let mut placed_dirs: Vec<(f32, f32)> = Vec::new();
        let mut shown: Vec<&Entry> = Vec::new();
        let mut misses = 0;
        for e in dirs.iter().take(cap + 3) {
            if shown.len() >= cap {
                break;
            }
            let count = if self.scanner.cached(&e.path) {
                let l = self.scanner.get(&e.path);
                l.dirs(self.hidden).count() + l.files(self.hidden).count()
            } else {
                8
            };
            let r = self.radius(cd, count);
            // A long name may not fit where a shorter one would: try the next folder.
            let Some(&(x, y)) = spots.iter().find(|&&(x, y)| self.free(&self.dir_box(x, y, r, &e.name, cd), pad, (px, py), i)) else {
                misses += 1;
                if misses >= 3 {
                    break;
                }
                continue;
            };
            self.boxes.push(self.dir_box(x, y, r, &e.name, cd));
            placed_dirs.push((x, y));
            shown.push(e);
        }
        // "+N" for the rest; if even that has no room, it takes the last folder's spot.
        let mut more: Option<(f32, f32, usize)> = None;
        if shown.len() < nd && !shown.is_empty() && depth == 1 {
            let r = 13.0 * s;
            let mb = |x: f32, y: f32| Box2 { x0: x - r - 2.0, y0: y - r - 2.0, x1: x + r + 2.0, y1: y + r + 2.0 };
            if let Some(&(x, y)) = spots.iter().find(|&&(x, y)| self.free(&mb(x, y), pad, (px, py), i)) {
                self.boxes.push(mb(x, y));
                more = Some((x, y, nd - shown.len()));
            } else if let Some((x, y)) = placed_dirs.pop() {
                shown.pop();
                self.boxes.pop();
                self.boxes.push(mb(x, y));
                more = Some((x, y, nd - shown.len()));
            }
        }
        if kids.is_empty() && shown.is_empty() && more.is_none() {
            return false;
        }

        // Hand out the chosen spots in order around the parent, by name, so
        // the fan reads alphabetically instead of by which spot was free first.
        let ang = |&(x, y): &(f32, f32)| {
            let (vx, vy) = (x - px, y - py);
            (vx * -dir.1 + vy * dir.0).atan2(vx * dir.0 + vy * dir.1)
        };
        let (orig_spots, orig_shown) = (placed_dirs.clone(), shown.clone());
        placed_dirs.sort_by(|a, b| ang(a).partial_cmp(&ang(b)).unwrap_or(Ordering::Equal));
        shown.sort_by_key(|e| e.name.to_lowercase());
        // Labels differ in width, so a swap can make two collide or leave the
        // patch; if it does, keep the order they were placed in.
        let swapped: Vec<Box2> = shown.iter().zip(&placed_dirs).map(|(e, &(x, y))| self.dir_box(x, y, self.radius(cd, 150), &e.name, cd)).collect();
        let n_dirs = shown.len() + usize::from(more.is_some());
        let others = &self.boxes[..self.boxes.len() - n_dirs];
        let clash = swapped.iter().enumerate().any(|(a, b)| {
            !b.inside(&self.patch[i])
                || swapped[a + 1..].iter().any(|o| b.hits(o, 2.0))
                || others.iter().enumerate().any(|(j, o)| j != i && b.hits(o, 2.0))
        });
        if clash {
            placed_dirs = orig_spots;
            shown = orig_shown;
        }
        // Boxes were pushed in placement order; rebuild them to match the new assignment.
        let nboxes = self.boxes.len();
        let first_dir_box = nboxes - shown.len() - usize::from(more.is_some());
        let more_box = more.map(|_| self.boxes[nboxes - 1]);
        self.boxes.truncate(first_dir_box);
        for (e, &(x, y)) in shown.iter().zip(&placed_dirs) {
            let mut n = blank(NodeKind::Dir, format!("d:{}", e.path.display()), e.path.clone(), e.name.clone(), cd, Some(i));
            n.entry = Some((*e).clone());
            (n.x, n.y) = (x, y);
            // Radius is settled in `finish`; reserve the box for a typical one.
            self.boxes.push(self.dir_box(x, y, self.radius(cd, 150), &e.name, cd));
            kids.push(n);
        }
        if let (Some((x, y, k)), Some(b)) = (more, more_box) {
            let mut n = blank(NodeKind::MoreDirs(k), format!("m:{}", path.display()), path.clone(), format!("+{k}"), cd, Some(i));
            (n.x, n.y) = (x, y);
            self.boxes.push(b);
            kids.push(n);
        }
        let pt = self.patch[i];
        self.patch.extend(kids.iter().map(|_| pt));
        self.nodes.extend(kids);
        debug_assert_eq!(self.nodes.len(), self.boxes.len());
        self.nodes[i].children = (base..self.nodes.len()).collect();
        self.nodes[i].expanded = true;
        self.nodes[i].file_total = nf;
        self.nodes[i].dir_total = nd;
        self.nodes[i].listing = Some(listing);
        true
    }
}

pub fn build(scanner: &Scanner, root: &Path, p: &Params) -> Layout {
    let home = crate::places::home();
    let avail_h = p.h - p.top - p.bottom;
    let cx = p.w / 2.0;
    let cy = p.top + avail_h / 2.0;

    // Warm the cache: the root, its subfolders, and their subfolders.
    let root_l = scanner.get(root);
    let lvl1: Vec<PathBuf> = root_l
        .dirs(p.hidden)
        .filter(|e| !e.is_link && !is_noise_dir(&e.name))
        .map(|e| e.path.clone())
        .collect();
    scanner.prefetch(&lvl1);
    let mut lvl2: Vec<(i64, PathBuf)> = Vec::new();
    for d in &lvl1 {
        let l = scanner.get(d);
        lvl2.extend(l.dirs(p.hidden).filter(|e| !e.is_link && !is_noise_dir(&e.name)).map(|e| (e.mtime, e.path.clone())));
    }
    lvl2.sort_by(|a, b| b.0.cmp(&a.0));
    lvl2.truncate(300);
    scanner.prefetch(&lvl2.into_iter().map(|x| x.1).collect::<Vec<_>>());

    let mut best: Option<Layout> = None;
    for &scale in &[1.0f32, 0.88, 0.78, 0.68] {
        let l = attempt(scanner, root, p, &home, (cx, cy), scale);
        let fits = l.overflow == 0;
        let better = match &best {
            None => true,
            // Showing every main folder beats everything else.
            Some(b) => (fits && b.overflow > 0) || (fits == (b.overflow == 0) && l.score > b.score + 1e-6),
        };
        if better {
            best = Some(l);
        }
    }
    best.expect("at least one layout")
}

#[allow(clippy::too_many_arguments)]
fn attempt(scanner: &Scanner, root: &Path, p: &Params, home: &Path, c: (f32, f32), scale: f32) -> Layout {
    let (cx, cy) = c;
    let mut b = Builder {
        scanner,
        hidden: p.hidden,
        home: home.to_path_buf(),
        now: now_secs(),
        scale,
        max_depth: p.max_depth.unwrap_or(3).clamp(1, 5),
        bounds: Box2 { x0: 6.0, y0: p.top, x1: p.w - 6.0, y1: p.h - p.bottom },
        cx,
        cy,
        nodes: vec![],
        boxes: vec![],
        patch: vec![],
    };
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
    let name = if root == home { "Home".to_string() } else { name };
    let listing = scanner.get(root);
    let mut rn = blank(NodeKind::Root, format!("d:{}", root.display()), root.to_path_buf(), name.clone(), 0, None);
    rn.listing = Some(listing.clone());
    (rn.x, rn.y) = (cx, cy);
    rn.r = bubble_base(0) * scale;
    // The folder itself is not drawn (the breadcrumb names it); it only anchors the tree.
    b.boxes.push(Box2 { x0: cx, y0: cy, x1: cx, y1: cy });
    b.patch.push(b.bounds);
    b.nodes.push(rn);

    // ---- main folders: one patch of the screen each, in reading order ------------
    let mut dirs: Vec<&Entry> = listing.dirs(p.hidden).collect();
    let mut files: Vec<&Entry> = listing.files(p.hidden).collect();
    dirs.sort_by(|a, b2| b.dir_score(b2, 1, root).partial_cmp(&b.dir_score(a, 1, root)).unwrap_or(Ordering::Equal));
    files.sort_by(|a, b2| b2.mtime.cmp(&a.mtime));
    let (nd, nf) = (dirs.len(), files.len());
    let mut area = b.bounds;
    // Loose files (those in no subfolder) get one wide box, always at the
    // bottom centre just above the dock. The folders keep to the space above it.
    const ZOOM: f32 = 1.12;
    let zs = scale * ZOOM;
    let loose = (nf > 0).then(|| {
        let room = ((area.x1 - area.x0) - 20.0).min(980.0);
        let max_cols = ((room / (225.0 * zs)).floor() as usize).clamp(1, 4);
        // Two rows at most, so the folders keep the screen; more when there are none.
        let max_rows = if nd == 0 { 6 } else if area.y1 - area.y0 < 480.0 { 1 } else { 2 };
        let k = nf.min(max_cols * max_rows);
        let cols = k.min(max_cols);
        // Never so narrow that the title row has no room for the hover details.
        let w = (cols as f32 * 225.0 * zs).max(600.0).min(room);
        let h = CardDims::height(k.div_ceil(cols), false, zs) + CardDims::HEAD * zs;
        let (x, y1) = ((area.x0 + area.x1) / 2.0, area.y1 + 4.0);
        (Box2 { x0: x - w / 2.0, y0: y1 - h, x1: x + w / 2.0, y1 }, k, cols)
    });
    if let Some((lb, ..)) = &loose {
        area.y1 = lb.y0 - 10.0;
        b.bounds = area;
        b.patch[0] = area;
    }
    let (aw, ah) = (area.x1 - area.x0 - 16.0, area.y1 - area.y0 - 8.0);
    let (min_w, min_h) = (190.0 * scale, 112.0 * scale);

    // The patches of a cols x rows grid.
    let free_cells = |cols: usize, rows: usize, cap: bool| -> Vec<Box2> {
        let (mut cw, mut ch) = (aw / cols as f32, ah / rows as f32);
        if cap {
            // With only a few folders, keep the patches a sensible size and centre them.
            cw = cw.min(460.0 * scale);
            ch = ch.min(330.0 * scale);
        }
        let (ox, oy) = ((aw - cw * cols as f32) / 2.0, (ah - ch * rows as f32) / 2.0);
        let mut v = Vec::with_capacity(cols * rows);
        for row in 0..rows {
            for col in 0..cols {
                let (x0, y0) = (area.x0 + 8.0 + ox + col as f32 * cw, area.y0 + 4.0 + oy + row as f32 * ch);
                let c = Box2 { x0, y0, x1: x0 + cw, y1: y0 + ch };
                v.push(c);
            }
        }
        v
    };
    let (max_cols, max_rows) = (((aw / min_w).floor() as usize).max(1), ((ah / min_h).floor() as usize).max(1));
    let max_cells = free_cells(max_cols, max_rows, false).len().max(1);
    let overflow = if nd > max_cells { nd - max_cells + 1 } else { 0 };
    let m = nd - overflow.min(nd);
    let need = (m + usize::from(overflow > 0)).max(1);
    // Columns x rows whose patches are closest to a comfortable shape
    // (room for a bubble with its files card beside it).
    let mut best: Option<(f32, usize, Vec<Box2>)> = None;
    for cols in 1..=max_cols.min(need) {
        for rows in need.div_ceil(cols)..=max_rows {
            let cells = free_cells(cols, rows, true);
            if cells.len() < need {
                continue;
            }
            let (cw, ch) = (cells[0].x1 - cells[0].x0, cells[0].y1 - cells[0].y0);
            let err = ((cw / ch).ln() - 1.9f32.ln()).abs();
            if best.as_ref().map_or(true, |b| err < b.0) {
                best = Some((err, cols, cells));
            }
            break;
        }
    }
    let (_, cols, cells) = best.unwrap_or_else(|| (0.0, max_cols, free_cells(max_cols, max_rows, false)));
    let mut shown: Vec<&Entry> = dirs[..m].to_vec();
    shown.sort_by_key(|e| e.name.to_lowercase());

    let r1 = bubble_base(1) * scale;
    let mut kids = Vec::new();
    let n_items = shown.len() + usize::from(overflow > 0);
    for (k, patch) in cells.iter().copied().enumerate().take(n_items) {
        let cw = patch.x1 - patch.x0;
        // The bubble sits at the patch's left so its branch has the rest.
        let lab = (label_max(1) * scale / 2.0).min(cw / 2.0 - 4.0);
        // Vertically centred (bubble plus its label), so branches can fan out
        // above and below it.
        let label_h = label_font(1) * scale.max(0.9) + 9.0;
        let y = (patch.y0 + (patch.y1 - patch.y0 - label_h) / 2.0).max(patch.y0 + r1 + 8.0);
        let x = patch.x0 + lab.max(r1) + 6.0;
        let mut n = if k < shown.len() {
            let e = shown[k];
            let mut n = blank(NodeKind::Dir, format!("d:{}", e.path.display()), e.path.clone(), e.name.clone(), 1, Some(0));
            n.entry = Some(e.clone());
            b.boxes.push(b.dir_box(x, y, r1, &e.name, 1));
            n
        } else {
            b.boxes.push(Box2 { x0: x - r1, y0: y - r1, x1: x + r1, y1: y + r1 });
            blank(NodeKind::MoreDirs(overflow), format!("m:{}", root.display()), root.to_path_buf(), format!("+{overflow}"), 1, Some(0))
        };
        (n.x, n.y) = (x, y);
        n.cell = [patch.x0, patch.y0, patch.x1, patch.y1];
        b.patch.push(patch);
        kids.push(n);
    }
    if let Some((lb, k, cols)) = loose {
        let mut n = blank(NodeKind::Files, format!("f:{}", root.display()), root.to_path_buf(), String::new(), 1, Some(0));
        n.files = files[..k].iter().map(|e| (*e).clone()).collect();
        n.file_total = nf;
        n.zoom = ZOOM;
        n.cols = cols;
        n.head = CardDims::HEAD;
        (n.w, n.h) = (lb.x1 - lb.x0, lb.y1 - lb.y0);
        (n.x, n.y) = ((lb.x0 + lb.x1) / 2.0, (lb.y0 + lb.y1) / 2.0);
        n.cell = [lb.x0, lb.y0, lb.x1, lb.y1];
        b.boxes.push(Builder::card_box(n.x, n.y, n.w, n.h));
        b.patch.push(lb);
        kids.push(n);
    }
    b.nodes.extend(kids);
    b.nodes[0].children = (1..b.nodes.len()).collect();
    b.nodes[0].expanded = true;
    b.nodes[0].file_total = nf;
    b.nodes[0].dir_total = nd;

    // ---- open folders, most promising first, while there is room beside them ----
    let mut heap = BinaryHeap::new();
    let push = |b: &Builder, heap: &mut BinaryHeap<Cand>, i: usize| {
        let n = &b.nodes[i];
        if n.kind != NodeKind::Dir || n.depth >= b.max_depth {
            return;
        }
        let e = n.entry.as_ref().unwrap();
        if e.is_link || is_noise_dir(&e.name) {
            return;
        }
        let parent = &b.nodes[n.parent.unwrap()].path;
        heap.push(Cand(b.dir_score(e, n.depth, parent), i));
    };
    for i in 1..b.nodes.len() {
        push(&b, &mut heap, i);
    }
    while let Some(Cand(_, i)) = heap.pop() {
        if b.expand(i) {
            for c in b.nodes[i].children.clone() {
                push(&b, &mut heap, c);
            }
        }
    }

    let mut score = 0.0;
    for n in &b.nodes {
        let near = 0.6f64.powi(n.depth.saturating_sub(1) as i32);
        score += near
            * match n.kind {
                NodeKind::Root => 0.0,
                NodeKind::Dir => 1.0,
                NodeKind::MoreDirs(_) => 0.1,
                NodeKind::Files => 0.4 + 0.8 * n.files.len() as f64,
            };
    }
    score *= (scale as f64).powf(2.5);
    let depth = b.nodes.iter().map(|n| n.depth).max().unwrap_or(0);
    let mut l = Layout { nodes: b.nodes, cx, cy, scale, depth, score, cols, overflow };
    finish(&mut l, scanner, p.hidden);
    l
}

/// Final sizes: bubble radius from how much is inside, fonts, label widths.
fn finish(l: &mut Layout, scanner: &Scanner, hidden: bool) {
    let s = l.scale;
    let unopened: Vec<PathBuf> =
        l.nodes.iter().filter(|n| n.kind == NodeKind::Dir && !n.expanded).map(|n| n.path.clone()).collect();
    scanner.prefetch(&unopened);
    for n in l.nodes.iter_mut() {
        if n.kind == NodeKind::Dir && !n.expanded {
            let li = scanner.get(&n.path);
            n.dir_total = li.dirs(hidden).count();
            n.file_total = li.files(hidden).count();
            n.listing = Some(li);
        }
        n.font = label_font(n.depth) * s.max(0.9);
        match n.kind {
            NodeKind::Root | NodeKind::Dir => {
                let count = (n.dir_total + n.file_total) as f32;
                let k = 0.8 + 0.3 * ((1.0 + count).ln() / 151.0f32.ln()).min(1.0);
                // Main folders are all one size, so the rows read as rows.
                n.r = bubble_base(n.depth) * if n.depth <= 1 { 1.0 } else { k } * s;
                n.label_w = label_max(n.depth) * s;
            }
            NodeKind::MoreDirs(_) => {
                n.r = if n.depth == 1 { bubble_base(1) * 0.9 * s } else { 13.0 * s };
                n.label_w = 50.0 * s;
            }
            NodeKind::Files => {}
        }
    }
}

/// Short human summary of a layout, for `--print`.
pub fn describe(l: &Layout) -> String {
    let dirs = l.nodes.iter().filter(|n| n.kind == NodeKind::Dir).count();
    let main = l.nodes.iter().filter(|n| n.kind == NodeKind::Dir && n.depth == 1).count();
    let opened = l.nodes.iter().filter(|n| n.expanded && n.depth > 0).count();
    let cards = l.nodes.iter().filter(|n| n.kind == NodeKind::Files).count();
    let rows: usize = l.nodes.iter().map(|n| n.files.len()).sum();
    format!(
        "depth {}, {} columns, scale {:.2}, {} main folders{}, {} folders in all ({} opened), {} file cards / {} file rows",
        l.depth,
        l.cols,
        l.scale,
        main,
        if l.overflow > 0 { format!(" (+{} not shown)", l.overflow) } else { String::new() },
        dirs,
        opened,
        cards,
        rows
    )
}
