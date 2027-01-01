//! Toolkit-independent app state: navigation, hit testing, popups and
//! animation timing. The Wayland side feeds it input and asks it to draw.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::layout::{self, CardDims, Layout, NodeKind, Params};
use crate::places::{self, Place};
use crate::scan::{now_secs, Entry, Scanner};
use crate::search::{self, Hit, Index, Results};
use crate::text::{Fonts, Style};
use crate::thumbs::Thumbs;

pub const TRANSITION: Duration = Duration::from_millis(520);
pub const POPUP: Duration = Duration::from_millis(250);
const DOUBLE_CLICK: Duration = Duration::from_millis(420);

pub const TOP: f32 = 52.0;
pub const BOTTOM: f32 = 84.0;
pub const PANEL_HEAD: f32 = 110.0;
pub const SEARCH_ROW: f32 = 46.0;
pub const SEARCH_HEAD: f32 = 46.0;
pub const SPROUT_ROW: f32 = 29.0;
pub const PANEL_ROW: f32 = 42.0;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn centered(cx: f32, cy: f32, w: f32, h: f32) -> Rect {
        Rect { x: cx - w / 2.0, y: cy - h / 2.0, w, h }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn lerp(&self, o: &Rect, t: f32) -> Rect {
        Rect {
            x: self.x + (o.x - self.x) * t,
            y: self.y + (o.y - self.y) * t,
            w: self.w + (o.w - self.w) * t,
            h: self.h + (o.h - self.h) * t,
        }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.25;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    Modified,
    Name,
    Size,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Node(usize),
    CardRow(usize, usize),
    CardMore(usize),
    Dock(usize),
    Crumb(usize),
    PanelRow(usize),
    PanelSort(Sort),
    PanelClose,
    PanelBody,
    PreviewOpen,
    PreviewFolder,
    PreviewBody,
    /// A row in the search result boxes: (0 folders / 1 files, row).
    SearchRow(usize, usize),
    SearchBody,
    /// A match shown beside a main folder while typing: (node, row).
    Sprout(usize, usize),
}

impl Target {
    /// The file or folder a row stands for.
    fn entry<'a>(&self, ui: &'a Ui) -> Option<&'a Entry> {
        match *self {
            Target::CardRow(n, r) => ui.layout.as_ref()?.nodes.get(n)?.files.get(r),
            Target::PanelRow(r) => ui.panel.as_ref()?.files.get(r),
            Target::SearchRow(0, r) => ui.search.as_ref()?.res.folders.get(r).map(|h| &h.entry),
            Target::SearchRow(_, r) => ui.search.as_ref()?.res.files.get(r).map(|h| &h.entry),
            Target::Sprout(n, k) => {
                let node = ui.layout.as_ref()?.nodes.get(n)?;
                ui.search.as_ref()?.res.groups.get(&node.path)?.hits.get(k).map(|h| &h.entry)
            }
            _ => None,
        }
    }
    fn file<'a>(&self, ui: &'a Ui) -> Option<&'a Entry> {
        self.entry(ui).filter(|e| !e.is_dir)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    Back,
    Home,
    Folder,
    Drive,
    Eye,
    Files,
    Close,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DockAction {
    Back,
    Home,
    Root,
    Place(usize),
    Hidden,
    OpenInFiles,
    Close,
}

#[derive(Clone, Debug)]
pub struct DockItem {
    pub action: DockAction,
    pub icon: Icon,
    pub label: String,
    pub rect: Rect,
    pub enabled: bool,
    pub active: bool,
    /// Draw a separator before this item.
    pub sep: bool,
}

pub struct Crumb {
    pub label: String,
    pub path: PathBuf,
    pub rect: Rect,
}

pub struct Panel {
    /// Listing subfolders (from a "+N" bubble) rather than files.
    pub folders: bool,
    pub title: String,
    /// Everything in the folder; `files` is what the filter lets through.
    pub all: Vec<Entry>,
    pub filter: String,
    pub files: Vec<Entry>,
    pub sort: Sort,
    pub from: Rect,
    pub to: Rect,
    pub t0: Instant,
    pub closing: bool,
    pub scroll: f32,
}

impl Panel {
    pub fn progress(&self, now: Instant) -> f32 {
        let p = (now.saturating_duration_since(self.t0).as_secs_f32() / POPUP.as_secs_f32()).min(1.0);
        if self.closing { 1.0 - p } else { p }
    }
    pub fn list_rect(&self) -> Rect {
        Rect::new(self.to.x, self.to.y + PANEL_HEAD, self.to.w, self.to.h - PANEL_HEAD - 8.0)
    }
    pub fn max_scroll(&self) -> f32 {
        (self.files.len() as f32 * PANEL_ROW - self.list_rect().h).max(0.0)
    }
    pub fn sort_rects(&self) -> [(Sort, Rect); 3] {
        let y = self.to.y + 18.0;
        let right = self.to.right() - 56.0;
        [
            (Sort::Size, Rect::new(right - 64.0, y, 60.0, 30.0)),
            (Sort::Name, Rect::new(right - 134.0, y, 66.0, 30.0)),
            (Sort::Modified, Rect::new(right - 232.0, y, 94.0, 30.0)),
        ]
    }
    pub fn close_rect(&self) -> Rect {
        Rect::new(self.to.right() - 48.0, self.to.y + 18.0, 30.0, 30.0)
    }
    pub fn filter_rect(&self) -> Rect {
        Rect::new(self.to.x + 20.0, self.to.y + 64.0, self.to.w - 40.0, 34.0)
    }
    fn refilter(&mut self) {
        let f = self.filter.to_lowercase();
        let tokens: Vec<&str> = f.split_whitespace().collect();
        self.files = self.all.iter().filter(|e| {
            let n = e.name.to_lowercase();
            tokens.iter().all(|t| n.contains(t))
        }).cloned().collect();
        self.scroll = 0.0;
        self.resort();
    }
    fn resort(&mut self) {
        match self.sort {
            Sort::Modified => self.files.sort_by(|a, b| b.mtime.cmp(&a.mtime)),
            Sort::Name => self.files.sort_by_key(|e| e.name.to_lowercase()),
            Sort::Size => self.files.sort_by(|a, b| b.size.cmp(&a.size)),
        }
    }
}

pub struct Preview {
    pub entry: Entry,
    pub from: Rect,
    pub to: Rect,
    pub t0: Instant,
    pub closing: bool,
}

impl Preview {
    pub const W: f32 = 460.0;
    pub const IMG_H: f32 = 300.0;
    pub const INFO_H: f32 = 150.0;
    pub fn progress(&self, now: Instant) -> f32 {
        let p = (now.saturating_duration_since(self.t0).as_secs_f32() / POPUP.as_secs_f32()).min(1.0);
        if self.closing { 1.0 - p } else { p }
    }
    pub fn image_rect(&self) -> Rect {
        Rect::new(self.to.x + 12.0, self.to.y + 12.0, self.to.w - 24.0, Self::IMG_H)
    }
    pub fn open_rect(&self) -> Rect {
        Rect::new(self.to.right() - 112.0, self.to.bottom() - 50.0, 98.0, 36.0)
    }
    pub fn folder_rect(&self) -> Rect {
        Rect::new(self.to.right() - 262.0, self.to.bottom() - 50.0, 140.0, 36.0)
    }
}

/// Type-to-search over everything under the current folder.
pub struct Search {
    pub query: String,
    pub index: Arc<Index>,
    pub res: Results,
    seen: usize,
    last_calc: Instant,
    /// When searching started.
    pub t0: Instant,
    /// Last keystroke: paths and pulses restart from here.
    pub changed: Instant,
    /// The two result boxes are showing.
    pub open: bool,
    pub open_t0: Instant,
    /// Selected row: (0 folders / 1 files, row).
    pub sel: (usize, usize),
    pub scroll: [f32; 2],
}

/// The matches drawn beside one main folder while typing.
pub struct Sprout {
    pub node: usize,
    pub count: usize,
    pub own: bool,
    pub rows: Vec<(Rect, Hit)>,
}

pub struct Transition {
    pub old: Option<Layout>,
    pub t0: Instant,
    /// Where the view zooms from: the folder that was clicked (going in), or
    /// where the folder we left now sits (going out).
    pub origin: Option<(f32, f32)>,
    pub zoom_in: bool,
}

/// What the last left click did, to tell a double-click from two clicks.
struct LastClick {
    at: Instant,
    pos: (f32, f32),
    /// The file that was clicked. Kept, as lists can change between the clicks.
    file: Option<Entry>,
    /// It changed the view, so a second click would land on something else.
    moved: bool,
}

pub enum Cmd {
    Nothing,
    Redraw,
    /// Open a path or URI with the desktop's default app, then quit.
    OpenAndQuit(OsString),
    Quit,
}

pub struct Ui {
    pub scanner: Scanner,
    pub fonts: Arc<Fonts>,
    pub thumbs: Thumbs,
    pub w: f32,
    pub h: f32,
    pub root: PathBuf,
    prev_root: Option<PathBuf>,
    pub history: Vec<PathBuf>,
    pub hidden: bool,
    pub max_depth: Option<usize>,
    pub layout: Option<Layout>,
    pub trans: Option<Transition>,
    pub panel: Option<Panel>,
    pub preview: Option<Preview>,
    pub search: Option<Search>,
    pub places: Vec<Place>,
    /// `status()` as of this frame, for drawing while the layout is checked out.
    pub status_line: Option<String>,
    pub dock: Vec<DockItem>,
    pub dock_rect: Rect,
    pub crumbs: Vec<Crumb>,
    pub crumb_rect: Rect,
    pub hover: Option<Target>,
    pub pointer: (f32, f32),
    last_click: Option<LastClick>,
    /// When the scanner last started afresh.
    scanned: Instant,
    pub dim: f32,
    /// Darkest point of the soft halo behind everything drawn.
    pub halo: f32,
    pub theme: crate::theme::Theme,
    pub opened_at: Instant,
    /// Last layout build time, for --print.
    pub build_ms: f32,
}

impl Ui {
    pub fn new(fonts: Arc<Fonts>, thumbs: Thumbs, root: PathBuf, hidden: bool, dim: f32, max_depth: Option<usize>) -> Ui {
        let mut places = places::bookmarks();
        for d in places::drives() {
            // The root filesystem has its own button beside Home.
            if d.path.as_deref() != Some(Path::new("/")) && !places.iter().any(|p| p.path.is_some() && p.path == d.path) {
                places.push(d);
            }
        }
        Ui {
            scanner: Scanner::default(),
            fonts,
            thumbs,
            w: 0.0,
            h: 0.0,
            root,
            prev_root: None,
            history: vec![],
            hidden,
            max_depth,
            layout: None,
            trans: None,
            panel: None,
            preview: None,
            search: None,
            places,
            status_line: None,
            dock: vec![],
            dock_rect: Rect::default(),
            crumbs: vec![],
            crumb_rect: Rect::default(),
            hover: None,
            pointer: (-1.0, -1.0),
            last_click: None,
            scanned: Instant::now(),
            dim,
            halo: 0.62,
            theme: crate::theme::Theme::load(None),
            opened_at: Instant::now(),
            build_ms: 0.0,
        }
    }

    pub fn resize(&mut self, w: f32, h: f32, now: Instant) {
        if (w - self.w).abs() < 0.5 && (h - self.h).abs() < 0.5 && self.layout.is_some() {
            return;
        }
        let first = self.layout.is_none();
        self.w = w;
        self.h = h;
        self.rebuild(now, !first);
        if first {
            self.trans = Some(Transition { old: None, t0: now, origin: None, zoom_in: true });
        }
    }

    fn params(&self) -> Params {
        Params { w: self.w, h: self.h, top: TOP, bottom: BOTTOM, hidden: self.hidden, max_depth: self.max_depth }
    }

    fn rebuild(&mut self, now: Instant, animate: bool) {
        let t = Instant::now();
        // Listings are only kept briefly, so files added or removed while the
        // explorer is up show when you move around.
        if t.duration_since(self.scanned) > Duration::from_secs(3) {
            self.scanner = Scanner::default();
            self.scanned = t;
        }
        let l = layout::build(&self.scanner, &self.root, &self.params());
        self.build_ms = t.elapsed().as_secs_f32() * 1000.0;
        let old = self.layout.replace(l);
        if animate {
            // Going into a folder zooms out of its bubble; coming back zooms
            // back toward where that folder now is.
            let new = self.layout.as_ref();
            let prev = self.prev_root.take();
            let going_in = old.as_ref().and_then(|o| o.nodes.iter().find(|n| n.kind == NodeKind::Dir && n.path == self.root)).map(|n| (n.x, n.y));
            let coming_out = prev.as_ref().and_then(|p| {
                new.and_then(|l| l.nodes.iter().filter(|n| n.kind == NodeKind::Dir && p.starts_with(&n.path)).max_by_key(|n| n.depth)).map(|n| (n.x, n.y))
            });
            let (origin, zoom_in) = match (going_in, coming_out) {
                (Some(o), _) => (Some(o), true),
                (None, Some(o)) => (Some(o), false),
                _ => (None, true),
            };
            self.trans = Some(Transition { old, t0: now, origin, zoom_in });
        }
        self.layout_chrome();
        self.hover = None;
    }

    pub fn navigate(&mut self, path: PathBuf, now: Instant, push: bool) {
        if path == self.root || !path.is_dir() {
            return;
        }
        if push {
            self.history.push(self.root.clone());
        }
        self.prev_root = Some(std::mem::replace(&mut self.root, path));
        self.panel = None;
        self.preview = None;
        self.end_search();
        self.rebuild(now, true);
    }

    pub fn back(&mut self, now: Instant) {
        while let Some(p) = self.history.pop() {
            if p.is_dir() {
                self.navigate(p, now, false);
                return;
            }
        }
        // Nothing to go back to: go up to the parent folder instead.
        if let Some(p) = self.root.parent() {
            let p = p.to_path_buf();
            self.navigate(p, now, false);
        }
    }

    pub fn up(&mut self, now: Instant) {
        if let Some(p) = self.root.parent() {
            let p = p.to_path_buf();
            self.navigate(p, now, true);
        }
    }

    pub fn toggle_hidden(&mut self, now: Instant) {
        self.hidden = !self.hidden;
        self.panel = None;
        self.preview = None;
        self.end_search();
        self.rebuild(now, true);
    }

    pub fn animating(&self, now: Instant) -> bool {
        let tr = self.trans.as_ref().is_some_and(|t| now.duration_since(t.t0) < TRANSITION + Duration::from_millis(30));
        let pa = self.panel.as_ref().is_some_and(|p| now.duration_since(p.t0) < POPUP + Duration::from_millis(30));
        let pr = self.preview.as_ref().is_some_and(|p| now.duration_since(p.t0) < POPUP + Duration::from_millis(30));
        // Search keeps moving for a few seconds after each keystroke and while the index fills.
        let se = self.search.as_ref().is_some_and(|s| {
            now.saturating_duration_since(s.changed) < Duration::from_secs(4) || !s.index.done() || s.seen != s.index.len()
        });
        tr || pa || pr || se
    }

    // ---- search ---------------------------------------------------------------

    fn end_search(&mut self) {
        if let Some(s) = self.search.take() {
            s.index.cancel();
        }
    }

    fn start_search(&mut self, query: String, now: Instant) {
        self.end_search();
        self.search = Some(Search {
            query,
            index: Index::start(self.root.clone(), self.hidden),
            res: Results::default(),
            seen: 0,
            last_calc: now,
            t0: now,
            changed: now,
            open: false,
            open_t0: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
            sel: (1, 0),
            scroll: [0.0; 2],
        });
        self.recalc(now, true);
    }

    fn recalc(&mut self, now: Instant, typed: bool) {
        let root = self.root.clone();
        if let Some(s) = self.search.as_mut() {
            // More matches may arrive while the boxes are open: stay on the chosen one.
            let chosen = (s.open && !typed).then(|| if s.sel.0 == 0 { s.res.folders.get(s.sel.1) } else { s.res.files.get(s.sel.1) }.map(|h| h.entry.path.clone())).flatten();
            s.seen = s.index.len();
            s.res = search::query(&s.index, &root, &s.query);
            s.last_calc = now;
            if typed {
                s.changed = now;
                s.open = false;
                s.scroll = [0.0; 2];
                s.sel = (1, 0);
            }
            // Until the boxes are open nothing is chosen yet: start on the first file.
            if !s.open {
                s.sel = (1, 0);
            }
            if let Some(p) = chosen {
                let list = if s.sel.0 == 0 { &s.res.folders } else { &s.res.files };
                if let Some(i) = list.iter().position(|h| h.entry.path == p) {
                    s.sel.1 = i;
                }
            }
            let len = |c: usize| if c == 0 { s.res.folders.len() } else { s.res.files.len() };
            if len(s.sel.0) == 0 {
                s.sel = (1 - s.sel.0, 0);
            }
            s.sel.1 = s.sel.1.min(len(s.sel.0).saturating_sub(1));
        }
    }

    /// Block until the index is complete (offscreen rendering only).
    pub fn search_settle(&mut self, now: Instant) {
        if let Some(s) = self.search.as_ref() {
            while !s.index.done() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        self.recalc(now, false);
    }

    pub fn search_open(&self) -> bool {
        self.search.as_ref().is_some_and(|s| s.open)
    }

    /// Printable keys: filter an open file list, else search.
    pub fn key_text(&mut self, t: &str, now: Instant) -> Cmd {
        self.close_preview(now);
        if let Some(p) = self.panel.as_mut().filter(|p| !p.closing) {
            if p.filter.is_empty() && t.trim().is_empty() {
                return Cmd::Nothing;
            }
            p.filter.push_str(t);
            p.refilter();
            self.hover = None;
            return Cmd::Redraw;
        }
        match self.search.as_mut() {
            Some(s) => s.query.push_str(t),
            None => {
                if t.trim().is_empty() {
                    return Cmd::Nothing;
                }
                self.start_search(t.to_string(), now);
            }
        }
        self.recalc(now, true);
        self.hover = None;
        Cmd::Redraw
    }

    pub fn key_backspace(&mut self, now: Instant) -> Cmd {
        if let Some(p) = self.panel.as_mut().filter(|p| !p.closing) {
            if p.filter.pop().is_some() {
                p.refilter();
            }
            return Cmd::Redraw;
        }
        if let Some(s) = self.search.as_mut() {
            s.query.pop();
            if s.query.trim().is_empty() {
                self.end_search();
            } else {
                self.recalc(now, true);
            }
            self.hover = None;
            return Cmd::Redraw;
        }
        self.back(now);
        Cmd::Redraw
    }

    /// Arrow keys and Tab in the result boxes.
    pub fn key_nav(&mut self, dcol: i32, drow: i32) -> Cmd {
        let Some(s) = self.search.as_mut().filter(|s| s.open) else { return Cmd::Nothing };
        let len = |c: usize| if c == 0 { s.res.folders.len() } else { s.res.files.len() };
        if dcol != 0 {
            let c = 1 - s.sel.0;
            if len(c) > 0 {
                s.sel = (c, s.sel.1.min(len(c) - 1));
            }
        }
        if drow != 0 && len(s.sel.0) > 0 {
            s.sel.1 = (s.sel.1 as i32 + drow).clamp(0, len(s.sel.0) as i32 - 1) as usize;
        }
        let (c, r) = s.sel;
        let boxes = Self::search_boxes_for(self.w, self.h);
        let view = boxes[c].h - SEARCH_HEAD - 8.0;
        let y = r as f32 * SEARCH_ROW;
        s.scroll[c] = s.scroll[c].max(y + SEARCH_ROW - view).min(y);
        Cmd::Redraw
    }

    fn search_boxes_for(w: f32, h: f32) -> [Rect; 2] {
        let total = (w - 80.0).min(1180.0);
        let gap = 16.0;
        let lw = ((total - gap) * 0.4).floor();
        let x = w / 2.0 - total / 2.0;
        let y = TOP + 14.0;
        let bh = h - BOTTOM - 44.0 - y;
        [Rect::new(x, y, lw, bh), Rect::new(x + lw + gap, y, total - gap - lw, bh)]
    }

    /// The Folders and Files result boxes.
    pub fn search_boxes(&self) -> [Rect; 2] {
        Self::search_boxes_for(self.w, self.h)
    }

    pub fn search_list_rect(b: &Rect) -> Rect {
        Rect::new(b.x, b.y + SEARCH_HEAD, b.w, b.h - SEARCH_HEAD - 8.0)
    }

    /// Best matches to draw beside each main folder while typing.
    pub fn sprouts(&self) -> Vec<Sprout> {
        let (Some(s), Some(l)) = (self.search.as_ref(), self.layout.as_ref()) else { return vec![] };
        let mut out = Vec::new();
        let mut shown = 0;
        let mut more: Option<usize> = None;
        for (i, n) in l.nodes.iter().enumerate() {
            if n.depth != 1 {
                continue;
            }
            if matches!(n.kind, NodeKind::MoreDirs(_)) {
                more = Some(i);
                continue;
            }
            let Some(g) = s.res.groups.get(&n.path) else { continue };
            shown += g.count;
            let is_card = n.kind == NodeKind::Files;
            let left = if is_card { n.cell[0] + 14.0 } else { n.x + n.r + 34.0 };
            let top = n.cell[1] + 6.0;
            // The loose-files box is wide and low: its matches sit side by side.
            let cols = n.cols.max(1);
            let w = (n.cell[2] - 8.0 - left) / cols as f32 - if cols > 1 { 6.0 } else { 0.0 };
            let fit = (((n.cell[3] - n.cell[1] - 8.0) / SPROUT_ROW).floor() as usize).max(1);
            // In a crowded grid there is no room for names: the count badge carries it.
            let fit = if w < 150.0 { 0 } else { fit };
            let rows = g
                .hits
                .iter()
                .take((fit * cols).min(search::GROUP_HITS))
                .enumerate()
                .map(|(k, h)| (Rect::new(left + (k % cols) as f32 * (w + 6.0), top + (k / cols) as f32 * SPROUT_ROW, w.max(60.0), SPROUT_ROW - 3.0), h.clone()))
                .collect();
            out.push(Sprout { node: i, count: g.count, own: g.own, rows });
        }
        // Matches inside folders that did not fit on screen light up the "+N" bubble.
        if let Some(i) = more {
            let rest = s.res.total.saturating_sub(shown);
            if rest > 0 {
                out.push(Sprout { node: i, count: rest, own: false, rows: vec![] });
            }
        }
        out
    }

    fn open_hit(&mut self, e: Entry, from: Rect, now: Instant) -> Cmd {
        if e.is_dir {
            self.navigate(e.path, now, true);
        } else {
            self.open_preview(e, from, now);
        }
        Cmd::Redraw
    }

    fn search_row_rect(&self, col: usize, row: usize) -> Rect {
        let b = self.search_boxes()[col];
        let lr = Self::search_list_rect(&b);
        let sc = self.search.as_ref().map(|s| s.scroll[col]).unwrap_or(0.0);
        Rect::new(lr.x + 8.0, lr.y + row as f32 * SEARCH_ROW - sc, lr.w - 16.0, SEARCH_ROW)
    }

    /// A folder change is still animating.
    pub fn in_transition(&self, now: Instant) -> bool {
        self.trans.as_ref().is_some_and(|t| now.saturating_duration_since(t.t0) < TRANSITION)
    }

    /// Drop finished closing popups and transitions.
    pub fn tick(&mut self, now: Instant) {
        if self.trans.as_ref().is_some_and(|t| now.duration_since(t.t0) >= TRANSITION) {
            self.trans = None;
        }
        if self.panel.as_ref().is_some_and(|p| p.closing && now.duration_since(p.t0) >= POPUP) {
            self.panel = None;
        }
        if self.preview.as_ref().is_some_and(|p| p.closing && now.duration_since(p.t0) >= POPUP) {
            self.preview = None;
        }
        let stale = self.search.as_ref().is_some_and(|s| {
            s.index.len() != s.seen && now.saturating_duration_since(s.last_calc) >= Duration::from_millis(150)
        });
        if stale {
            self.recalc(now, false);
        }
    }

    // ---- chrome: breadcrumb and dock ----------------------------------------

    fn layout_chrome(&mut self) {
        let f = &self.fonts;
        // Breadcrumb.
        let home = places::home();
        let mut segs: Vec<(String, PathBuf)> = Vec::new();
        // Always starts at the root, so there is a way up from anywhere.
        segs.push(("Root".to_string(), PathBuf::from("/")));
        let (base, rest) = match self.root.strip_prefix(&home) {
            Ok(rest) => {
                segs.push(("Home".to_string(), home.clone()));
                (home.clone(), rest.to_path_buf())
            }
            Err(_) => (PathBuf::from("/"), self.root.strip_prefix("/").unwrap_or(&self.root).to_path_buf()),
        };
        let mut acc = base;
        for c in rest.components() {
            acc.push(c);
            segs.push((c.as_os_str().to_string_lossy().into_owned(), acc.clone()));
        }
        // Keep the last few segments if the path is long.
        let max_w = self.w * 0.7;
        let px = 14.0;
        let sep_w = 22.0;
        let widths: Vec<f32> = segs.iter().map(|(l, _)| f.measure(&f.fit(l, px, Style::Bold, 220.0, false), px, Style::Bold) + 16.0).collect();
        let mut start = 0;
        while start + 1 < segs.len() && widths[start..].iter().sum::<f32>() + sep_w * (segs.len() - start) as f32 > max_w {
            start += 1;
        }
        let total: f32 = widths[start..].iter().sum::<f32>() + sep_w * (segs.len() - start - 1) as f32;
        let mut x = self.w / 2.0 - total / 2.0;
        let y = 14.0;
        self.crumbs.clear();
        for (i, (label, path)) in segs.into_iter().enumerate().skip(start) {
            let w = widths[i];
            self.crumbs.push(Crumb { label: f.fit(&label, px, Style::Bold, 220.0, false), path, rect: Rect::new(x, y, w, 30.0) });
            x += w + sep_w;
        }
        self.crumb_rect = Rect::new(self.w / 2.0 - total / 2.0 - 10.0, y - 2.0, total + 20.0, 34.0);

        // Dock.
        let mut items = vec![
            DockItem { action: DockAction::Back, icon: Icon::Back, label: "Back".into(), rect: Rect::default(), enabled: !self.history.is_empty() || self.root.parent().is_some(), active: false, sep: false },
            DockItem { action: DockAction::Home, icon: Icon::Home, label: "Home".into(), rect: Rect::default(), enabled: true, active: self.root == home, sep: false },
            DockItem { action: DockAction::Root, icon: Icon::Drive, label: "Root".into(), rect: Rect::default(), enabled: true, active: self.root == Path::new("/"), sep: false },
        ];
        let mut first_pin = true;
        let mut first_drive = true;
        for (i, p) in self.places.iter().enumerate() {
            let is_drive = p.kind == places::PlaceKind::Drive;
            let sep = if is_drive { std::mem::take(&mut first_drive) } else { std::mem::take(&mut first_pin) };
            items.push(DockItem {
                action: DockAction::Place(i),
                icon: if is_drive { Icon::Drive } else { Icon::Folder },
                label: p.label.clone(),
                rect: Rect::default(),
                enabled: true,
                active: p.path.as_deref() == Some(self.root.as_path()),
                sep,
            });
        }
        items.push(DockItem { action: DockAction::Hidden, icon: Icon::Eye, label: String::new(), rect: Rect::default(), enabled: true, active: self.hidden, sep: true });
        items.push(DockItem { action: DockAction::OpenInFiles, icon: Icon::Files, label: String::new(), rect: Rect::default(), enabled: true, active: false, sep: false });
        items.push(DockItem { action: DockAction::Close, icon: Icon::Close, label: String::new(), rect: Rect::default(), enabled: true, active: false, sep: false });

        let h = 44.0;
        let px = 13.5;
        let avail = self.w - 24.0;
        let natural: Vec<f32> = items
            .iter()
            .map(|it| if it.label.is_empty() { 0.0 } else { f.measure(&f.fit(&it.label, px, Style::Regular, 120.0, false), px, Style::Regular) })
            .collect();
        // Cap every label at the same width, lowering the cap (longest
        // labels shrink first) until the dock fits; icons only as a last resort.
        let widths = |cap: f32| -> Vec<f32> {
            natural.iter().map(|&n| if n > 0.0 && cap > 0.0 { 40.0 + n.min(cap) + 8.0 } else { 40.0 }).collect()
        };
        let seps = items.iter().filter(|i| i.sep).count() as f32 * 14.0;
        let mut label_max = 120.0;
        let mut ws = widths(label_max);
        while ws.iter().sum::<f32>() + seps + 12.0 > avail && label_max > 0.0 {
            label_max = if label_max > 40.0 { label_max - 4.0 } else { 0.0 };
            ws = widths(label_max);
        }
        let total = ws.iter().sum::<f32>() + seps + 12.0;
        let x0 = self.w / 2.0 - total / 2.0;
        let y0 = self.h - 22.0 - h;
        self.dock_rect = Rect::new(x0, y0, total, h);
        let mut x = x0 + 6.0;
        for (it, w) in items.iter_mut().zip(ws) {
            if it.sep {
                x += 14.0;
            }
            if label_max > 0.0 && !it.label.is_empty() {
                it.label = f.fit(&it.label, px, Style::Regular, label_max, false);
            } else {
                it.label.clear();
            }
            it.rect = Rect::new(x, y0 + 4.0, w, h - 8.0);
            x += w;
        }
        self.dock = items;
    }

    // ---- hit testing ----------------------------------------------------------

    pub fn card_rect(n: &layout::Node) -> Rect {
        Rect::centered(n.x, n.y, n.w, n.h)
    }

    pub fn card_row_rect(n: &layout::Node, row: usize, s: f32) -> Rect {
        let s = s * n.zoom;
        let r = Self::card_rect(n);
        let pad = CardDims::PAD * s;
        let cols = n.cols.max(1);
        let gap = if cols > 1 { 12.0 * s } else { 0.0 };
        let w = (r.w - pad * 1.2 + gap) / cols as f32;
        let (col, line) = ((row % cols) as f32, (row / cols) as f32);
        Rect::new(r.x + pad * 0.6 + col * w, r.y + pad + n.head * s + line * CardDims::ROW * s, w - gap, CardDims::ROW * s)
    }

    pub fn card_foot_rect(n: &layout::Node, s: f32) -> Rect {
        let s = s * n.zoom;
        let r = Self::card_rect(n);
        let h = CardDims::FOOT * s;
        Rect::new(r.x, r.bottom() - h - CardDims::PAD * s * 0.5, r.w, h)
    }

    /// The box of files that are in no subfolder, when there is one.
    pub fn loose_box(&self) -> Option<&layout::Node> {
        self.layout.as_ref()?.nodes.iter().find(|n| n.kind == NodeKind::Files && n.head > 0.0)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Target> {
        if let Some(p) = self.preview.as_ref().filter(|p| !p.closing) {
            if p.to.contains(x, y) {
                if p.open_rect().contains(x, y) {
                    return Some(Target::PreviewOpen);
                }
                if p.folder_rect().contains(x, y) {
                    return Some(Target::PreviewFolder);
                }
                return Some(Target::PreviewBody);
            }
        }
        if let Some(p) = self.panel.as_ref().filter(|p| !p.closing) {
            if p.to.contains(x, y) {
                if p.close_rect().contains(x, y) {
                    return Some(Target::PanelClose);
                }
                for (s, r) in p.sort_rects() {
                    if r.contains(x, y) {
                        return Some(Target::PanelSort(s));
                    }
                }
                let lr = p.list_rect();
                if lr.contains(x, y) {
                    let i = ((y - lr.y + p.scroll) / PANEL_ROW) as usize;
                    if i < p.files.len() {
                        return Some(Target::PanelRow(i));
                    }
                }
                return Some(Target::PanelBody);
            }
            // While the list is open the bubbles underneath are inert.
        }
        if self.dock_rect.contains(x, y) {
            return self.dock.iter().position(|d| d.rect.contains(x, y) && d.enabled).map(Target::Dock);
        }
        let panel_open = self.panel.as_ref().is_some_and(|p| !p.closing);
        if let Some(s) = self.search.as_ref().filter(|_| !panel_open) {
            if s.open {
                for (col, b) in self.search_boxes().iter().enumerate() {
                    if b.contains(x, y) {
                        let lr = Self::search_list_rect(b);
                        let len = if col == 0 { s.res.folders.len() } else { s.res.files.len() };
                        if lr.contains(x, y) {
                            let i = ((y - lr.y + s.scroll[col]) / SEARCH_ROW) as usize;
                            if i < len {
                                return Some(Target::SearchRow(col, i));
                            }
                        }
                        return Some(Target::SearchBody);
                    }
                }
                return None;
            }
            for sp in self.sprouts() {
                if let Some(k) = sp.rows.iter().position(|(r, _)| r.contains(x, y)) {
                    return Some(Target::Sprout(sp.node, k));
                }
            }
        } else if let Some(i) = self.crumbs.iter().position(|c| c.rect.contains(x, y)) {
            return Some(Target::Crumb(i));
        }
        if self.panel.as_ref().is_some_and(|p| !p.closing) {
            return None;
        }
        let l = self.layout.as_ref()?;
        let s = l.scale;
        // While searching only the main folders are live: everything else has faded out.
        let searching = self.search.is_some();
        // Cards first (they are big), then bubbles, nearest first.
        for (i, n) in l.nodes.iter().enumerate() {
            if !searching && n.kind == NodeKind::Files && Self::card_rect(n).contains(x, y) {
                for r in 0..n.files.len() {
                    if Self::card_row_rect(n, r, s).contains(x, y) {
                        return Some(Target::CardRow(i, r));
                    }
                }
                return Some(Target::CardMore(i));
            }
        }
        let mut best: Option<(f32, usize)> = None;
        for (i, n) in l.nodes.iter().enumerate() {
            if n.kind == NodeKind::Files || n.kind == NodeKind::Root || (searching && n.depth != 1) {
                continue;
            }
            let d = ((x - n.x).powi(2) + (y - n.y).powi(2)).sqrt();
            let in_circle = d <= n.r + 8.0;
            let label = Rect::new(n.x - n.label_w / 2.0, n.y + n.r, n.label_w, n.font + 10.0);
            if (in_circle || label.contains(x, y)) && best.map_or(true, |(bd, _)| d < bd) {
                best = Some((d, i));
            }
        }
        best.map(|(_, i)| Target::Node(i))
    }

    pub fn clickable(&self, t: &Option<Target>) -> bool {
        !matches!(t, None | Some(Target::PanelBody) | Some(Target::PreviewBody) | Some(Target::SearchBody))
    }

    // ---- input ----------------------------------------------------------------

    pub fn motion(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            return true;
        }
        false
    }

    pub fn leave(&mut self) -> bool {
        self.pointer = (-1.0, -1.0);
        self.hover.take().is_some()
    }

    pub fn scroll(&mut self, dy: f32) -> bool {
        if let Some(p) = self.panel.as_mut().filter(|p| !p.closing) {
            let ms = p.max_scroll();
            p.scroll = (p.scroll + dy).clamp(0.0, ms);
            let (x, y) = self.pointer;
            self.hover = self.hit(x, y);
            return true;
        }
        if self.search_open() {
            let (x, y) = self.pointer;
            let boxes = self.search_boxes();
            let col = if boxes[0].contains(x, y) { 0 } else { 1 };
            let view = boxes[col].h - SEARCH_HEAD - 8.0;
            if let Some(s) = self.search.as_mut() {
                let len = if col == 0 { s.res.folders.len() } else { s.res.files.len() };
                let max = (len as f32 * SEARCH_ROW - view).max(0.0);
                s.scroll[col] = (s.scroll[col] + dy).clamp(0.0, max);
            }
            self.hover = self.hit(x, y);
            return true;
        }
        false
    }

    pub fn click(&mut self, x: f32, y: f32, button: u32, now: Instant) -> Cmd {
        let target = self.hit(x, y);
        // A second click on the same spot opens the file, even if the first
        // click's preview has popped up underneath the pointer.
        if button == BTN_LEFT {
            if let Some(c) = self.last_click.take() {
                let near = (c.pos.0 - x).abs() < 10.0 && (c.pos.1 - y).abs() < 10.0;
                if near && now.duration_since(c.at) < DOUBLE_CLICK {
                    if let Some(e) = c.file {
                        return Cmd::OpenAndQuit(e.path.into_os_string());
                    }
                    // Double-clicking a folder goes into it once; the second
                    // click must not hit whatever is there now, or close us.
                    if c.moved {
                        return Cmd::Nothing;
                    }
                }
            }
            if let Some(t) = &target {
                let file = t.file(self).cloned();
                let moved = file.is_none() && (matches!(t, Target::Node(_) | Target::CardMore(_) | Target::Crumb(_)) || t.entry(self).is_some());
                self.last_click = Some(LastClick { at: now, pos: (x, y), file, moved });
            }
        }

        if button == BTN_RIGHT || button == BTN_MIDDLE {
            // Right click: hand the folder (or a file's folder) to the file manager.
            let dir = match &target {
                Some(Target::Node(i)) => self.layout.as_ref().map(|l| l.nodes[*i].path.clone()),
                Some(Target::CardMore(i)) => self.layout.as_ref().map(|l| l.nodes[*i].path.clone()),
                Some(t) => t.entry(self).and_then(|e| if e.is_dir { Some(e.path.clone()) } else { e.path.parent().map(Path::to_path_buf) }),
                None => None,
            };
            return match dir {
                Some(d) => Cmd::OpenAndQuit(d.into_os_string()),
                None => Cmd::Nothing,
            };
        }
        if button != BTN_LEFT {
            return Cmd::Nothing;
        }

        match target {
            None => {
                if let Some(p) = self.preview.as_mut().filter(|p| !p.closing) {
                    p.closing = true;
                    p.t0 = now;
                    return Cmd::Redraw;
                }
                if let Some(p) = self.panel.as_mut().filter(|p| !p.closing) {
                    p.closing = true;
                    p.t0 = now;
                    return Cmd::Redraw;
                }
                if let Some(s) = self.search.as_mut() {
                    if s.open {
                        s.open = false;
                        s.open_t0 = now;
                    } else {
                        self.end_search();
                    }
                    return Cmd::Redraw;
                }
                Cmd::Quit
            }
            Some(Target::SearchBody) => Cmd::Redraw,
            Some(Target::SearchRow(col, r)) => {
                let Some(s) = self.search.as_mut() else { return Cmd::Nothing };
                s.sel = (col, r);
                let hit = if col == 0 { s.res.folders.get(r) } else { s.res.files.get(r) };
                let Some(e) = hit.map(|h| h.entry.clone()) else { return Cmd::Nothing };
                let from = self.search_row_rect(col, r);
                self.open_hit(e, from, now)
            }
            Some(Target::Sprout(n, k)) => {
                let Some((from, e)) = self.sprouts().into_iter().find(|sp| sp.node == n).and_then(|sp| sp.rows.get(k).map(|(r, h)| (*r, h.entry.clone()))) else {
                    return Cmd::Nothing;
                };
                self.open_hit(e, from, now)
            }
            Some(Target::Node(i)) => {
                let (kind, path) = {
                    let n = &self.layout.as_ref().unwrap().nodes[i];
                    (n.kind.clone(), n.path.clone())
                };
                match kind {
                    NodeKind::Root => self.up(now),
                    NodeKind::MoreDirs(_) => {
                        let n = &self.layout.as_ref().unwrap().nodes[i];
                        let from = Rect::centered(n.x, n.y, n.r * 2.0, n.r * 2.0);
                        self.open_panel(path, from, now, true);
                    }
                    _ => {
                        // Clicking a folder mid-search drills in: same words, narrower place.
                        let q = self.search.as_ref().map(|s| s.query.clone());
                        self.navigate(path, now, true);
                        if let Some(q) = q {
                            self.start_search(q, now);
                        }
                    }
                }
                Cmd::Redraw
            }
            Some(Target::CardRow(n, r)) => {
                let s = self.layout.as_ref().unwrap().scale;
                let node = &self.layout.as_ref().unwrap().nodes[n];
                let e = node.files[r].clone();
                let from = Self::card_row_rect(node, r, s);
                self.open_preview(e, from, now);
                Cmd::Redraw
            }
            Some(Target::CardMore(n)) => {
                let node = &self.layout.as_ref().unwrap().nodes[n];
                let (dir, from) = (node.path.clone(), Self::card_rect(node));
                self.open_panel(dir, from, now, false);
                Cmd::Redraw
            }
            Some(Target::Dock(i)) => self.dock_action(self.dock[i].action.clone(), now),
            Some(Target::Crumb(i)) => {
                let p = self.crumbs[i].path.clone();
                self.navigate(p, now, true);
                Cmd::Redraw
            }
            Some(Target::PanelRow(r)) => {
                let p = self.panel.as_ref().unwrap();
                if p.files[r].is_dir {
                    let d = p.files[r].path.clone();
                    self.navigate(d, now, true);
                    return Cmd::Redraw;
                }
                let lr = p.list_rect();
                let from = Rect::new(lr.x, lr.y + r as f32 * PANEL_ROW - p.scroll, lr.w, PANEL_ROW);
                let e = p.files[r].clone();
                self.open_preview(e, from, now);
                Cmd::Redraw
            }
            Some(Target::PanelSort(s)) => {
                if let Some(p) = self.panel.as_mut() {
                    p.sort = s;
                    p.scroll = 0.0;
                    p.resort();
                }
                Cmd::Redraw
            }
            Some(Target::PanelClose) => {
                if let Some(p) = self.panel.as_mut() {
                    p.closing = true;
                    p.t0 = now;
                }
                self.close_preview(now);
                Cmd::Redraw
            }
            Some(Target::PreviewOpen) => match &self.preview {
                Some(p) => Cmd::OpenAndQuit(p.entry.path.clone().into()),
                None => Cmd::Nothing,
            },
            Some(Target::PreviewFolder) => match self.preview.as_ref().and_then(|p| p.entry.path.parent()) {
                Some(d) => Cmd::OpenAndQuit(d.into()),
                None => Cmd::Nothing,
            },
            Some(Target::PanelBody) | Some(Target::PreviewBody) => {
                // Clicking the list's empty area closes a preview over it.
                if matches!(self.hit(x, y), Some(Target::PanelBody)) {
                    self.close_preview(now);
                }
                Cmd::Redraw
            }
        }
    }

    fn close_preview(&mut self, now: Instant) {
        if let Some(p) = self.preview.as_mut().filter(|p| !p.closing) {
            p.closing = true;
            p.t0 = now;
        }
    }

    pub fn key_escape(&mut self, now: Instant) -> Cmd {
        if self.preview.as_ref().is_some_and(|p| !p.closing) {
            self.close_preview(now);
            return Cmd::Redraw;
        }
        if let Some(p) = self.panel.as_mut().filter(|p| !p.closing) {
            p.closing = true;
            p.t0 = now;
            return Cmd::Redraw;
        }
        if let Some(s) = self.search.as_mut() {
            if s.open {
                s.open = false;
                s.open_t0 = now;
            } else {
                self.end_search();
            }
            return Cmd::Redraw;
        }
        // Escape walks back out the way you came in, and leaves from where you started.
        if !self.history.is_empty() {
            self.back(now);
            return Cmd::Redraw;
        }
        Cmd::Quit
    }

    pub fn key_enter(&mut self, now: Instant) -> Cmd {
        if let Some(p) = self.preview.as_ref().filter(|p| !p.closing) {
            return Cmd::OpenAndQuit(p.entry.path.clone().into());
        }
        // In a filtered file list, Enter takes the only file left.
        if let Some(p) = self.panel.as_ref().filter(|p| !p.closing && !p.filter.is_empty() && p.files.len() == 1) {
            let e = p.files[0].clone();
            if e.is_dir {
                self.navigate(e.path, now, true);
                return Cmd::Redraw;
            }
            return Cmd::OpenAndQuit(e.path.clone().into());
        }
        // A typed path ("/tmp", "~/projects") goes straight there.
        if let Some(dir) = self.search.as_ref().and_then(|s| typed_dir(&s.query)) {
            self.navigate(dir, now, true);
            return Cmd::Redraw;
        }
        let Some(s) = self.search.as_mut() else { return Cmd::Nothing };
        if s.res.total == 0 {
            return Cmd::Nothing;
        }
        // One match: take it. Otherwise the first Enter lists them, the second picks.
        let pick = if s.res.total == 1 && s.index.done() && s.seen == s.index.len() {
            s.res.folders.first().or(s.res.files.first())
        } else if s.open {
            if s.sel.0 == 0 { s.res.folders.get(s.sel.1) } else { s.res.files.get(s.sel.1) }
        } else {
            s.open = true;
            s.open_t0 = now;
            return Cmd::Redraw;
        };
        match pick.map(|h| h.entry.clone()) {
            Some(e) if e.is_dir => {
                self.navigate(e.path, now, true);
                Cmd::Redraw
            }
            Some(e) => Cmd::OpenAndQuit(e.path.clone().into()),
            None => Cmd::Nothing,
        }
    }

    pub fn dock_action(&mut self, a: DockAction, now: Instant) -> Cmd {
        match a {
            DockAction::Back => self.back(now),
            DockAction::Home => self.navigate(places::home(), now, true),
            DockAction::Root => self.navigate(PathBuf::from("/"), now, true),
            DockAction::Place(i) => {
                let p = self.places[i].clone();
                match p.path {
                    Some(path) if path.is_dir() => self.navigate(path, now, true),
                    _ => return Cmd::OpenAndQuit(p.uri.into()),
                }
            }
            DockAction::Hidden => self.toggle_hidden(now),
            DockAction::OpenInFiles => return Cmd::OpenAndQuit(self.root.clone().into()),
            DockAction::Close => return Cmd::Quit,
        }
        Cmd::Redraw
    }

    fn open_preview(&mut self, entry: Entry, from: Rect, now: Instant) {
        let w = Preview::W.min(self.w - 40.0);
        let h = 12.0 + Preview::IMG_H + Preview::INFO_H;
        // Beside the clicked row, never over it, so a second click still lands on it.
        let right_space = self.w - from.right() - 20.0;
        let left_space = from.x - 20.0;
        let x = if right_space >= w {
            from.right() + 14.0
        } else if left_space >= w {
            from.x - 14.0 - w
        } else if right_space >= left_space {
            self.w - 20.0 - w
        } else {
            20.0
        };
        let y = (from.y + from.h / 2.0 - h / 2.0).clamp(TOP, (self.h - BOTTOM - 40.0 - h).max(TOP));
        self.preview = Some(Preview { entry, from, to: Rect::new(x, y, w, h), t0: now, closing: false });
    }

    fn open_panel(&mut self, dir: PathBuf, from: Rect, now: Instant, folders: bool) {
        let listing = self.scanner.get(&dir);
        let files: Vec<Entry> = if folders {
            listing.dirs(self.hidden).cloned().collect()
        } else {
            listing.files(self.hidden).cloned().collect()
        };
        let title = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
        let title = if dir == places::home() { "Home".into() } else { title };
        let w = (self.w * 0.6).clamp(420.0f32.min(self.w - 40.0), 820.0);
        let avail = self.h - TOP - BOTTOM - 40.0;
        let h = (PANEL_HEAD + files.len() as f32 * PANEL_ROW + 12.0).min(avail - 16.0);
        let to = Rect::new(self.w / 2.0 - w / 2.0, TOP + (avail - h) / 2.0, w, h);
        let mut p = Panel { folders, title, all: files.clone(), filter: String::new(), files, sort: Sort::Modified, from, to, t0: now, closing: false, scroll: 0.0 };
        p.resort();
        self.preview = None;
        self.panel = Some(p);
    }

    /// One-line description of what the pointer is over.
    pub fn status(&self) -> Option<String> {
        if self.hover.is_none() {
            let s = self.search.as_ref()?;
            if let Some(d) = typed_dir(&s.query) {
                return Some(format!("Enter goes to {}", d.display()));
            }
            return Some(if s.res.total == 0 {
                if s.index.done() { "Nothing found".to_string() } else { "Searching…".to_string() }
            } else if s.open {
                "↑ ↓ choose  ·  Tab switches box  ·  Enter opens  ·  Esc back".to_string()
            } else {
                "Enter lists every match  ·  click a folder to search inside it  ·  Esc clears".to_string()
            });
        }
        let t = self.hover.as_ref()?;
        let now = now_secs();
        match t {
            Target::SearchRow(col, r) => {
                let s = self.search.as_ref()?;
                let h = if *col == 0 { s.res.folders.get(*r) } else { s.res.files.get(*r) }?;
                Some(if h.entry.is_dir { format!("{}  ·  click to go there", h.entry.path.display()) } else { format!("{}  ·  double-click to open", h.entry.path.display()) })
            }
            Target::Sprout(n, k) => {
                let node = self.layout.as_ref()?.nodes.get(*n)?;
                let h = self.search.as_ref()?.res.groups.get(&node.path)?.hits.get(*k)?;
                Some(if h.entry.is_dir { format!("{}  ·  click to go there", h.entry.path.display()) } else { format!("{}  ·  double-click to open", h.entry.path.display()) })
            }
            Target::Node(i) => {
                let n = &self.layout.as_ref()?.nodes[*i];
                match n.kind {
                    NodeKind::Root => Some(match self.root.parent() {
                        Some(p) => format!("Up to {}", p.display()),
                        None => "/".into(),
                    }),
                    NodeKind::MoreDirs(k) => Some(format!("{k} more folders in {} — click to list them", n.path.display())),
                    _ => {
                        let mut s = n.name.clone();
                        if n.listing.as_ref().is_some_and(|l| l.error.is_some()) {
                            s.push_str("  ·  cannot be read");
                        } else {
                            s.push_str(&format!("  ·  {} folders, {} files", n.dir_total, n.file_total));
                        }
                        if let Some(e) = &n.entry {
                            s.push_str(&format!("  ·  modified {}", rel_time(now, e.mtime)));
                        }
                        s.push_str("  ·  right-click: open in Files");
                        Some(s)
                    }
                }
            }
            Target::PanelRow(r) if self.panel.as_ref()?.files.get(*r)?.is_dir => {
                let e = self.panel.as_ref()?.files.get(*r)?;
                Some(format!("{}  ·  modified {}  ·  click to go there", e.name, rel_time(now, e.mtime)))
            }
            Target::CardRow(..) | Target::PanelRow(_) => {
                let e = t.file(self)?;
                Some(format!("{}  ·  {}  ·  {}  ·  double-click to open", e.name, human_size(e.size), rel_time(now, e.mtime)))
            }
            Target::CardMore(i) => {
                let n = &self.layout.as_ref()?.nodes[*i];
                Some(format!("All {} files in {}", n.file_total, n.path.display()))
            }
            Target::Dock(i) => {
                let d = &self.dock[*i];
                Some(match &d.action {
                    DockAction::Back => match (self.history.last(), self.root.parent()) {
                        (Some(p), _) => format!("Back to {}", p.display()),
                        (None, Some(p)) => format!("Up to {}", p.display()),
                        _ => "Back".into(),
                    },
                    DockAction::Home => "Home".into(),
                    DockAction::Root => "Root: the whole computer, with /tmp, /mnt and other drives".into(),
                    DockAction::Place(p) => {
                        let pl = &self.places[*p];
                        match &pl.path {
                            Some(path) => path.display().to_string(),
                            None => format!("{} (opens in Files)", pl.uri),
                        }
                    }
                    DockAction::Hidden => if self.hidden { "Hide hidden files".into() } else { "Show hidden files".into() },
                    DockAction::OpenInFiles => format!("Open {} in Files", self.root.display()),
                    DockAction::Close => "Close (Esc)".into(),
                })
            }
            Target::Crumb(i) => Some(self.crumbs[*i].path.display().to_string()),
            _ => None,
        }
    }
}

/// The folder a typed query names, if it is written as a path.
fn typed_dir(q: &str) -> Option<PathBuf> {
    let q = q.trim();
    let p = if q == "~" {
        places::home()
    } else if let Some(rest) = q.strip_prefix("~/") {
        places::home().join(rest)
    } else if q.starts_with('/') {
        PathBuf::from(q)
    } else {
        return None;
    };
    p.is_dir().then_some(p)
}

pub fn human_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else if v < 10.0 { format!("{v:.1} {}", U[i]) } else { format!("{v:.0} {}", U[i]) }
}

pub fn rel_time(now: i64, t: i64) -> String {
    let d = (now - t).max(0);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86399 => format!("{} h ago", d / 3600),
        86400..=604799 => format!("{} d ago", d / 86400),
        _ => short_date(t, now),
    }
}

/// Compact age for card rows: 5m, 3h, 2d, 6w, 2y.
pub fn age(now: i64, t: i64) -> String {
    let d = (now - t).max(0);
    match d {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", d / 60),
        3600..=86399 => format!("{}h", d / 3600),
        86400..=1209599 => format!("{}d", d / 86400),
        1209600..=31535999 => format!("{}w", d / 604800),
        _ => format!("{}y", d / 31536000),
    }
}

fn local(t: i64) -> libc::tm {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let tt = t as libc::time_t;
    unsafe { libc::localtime_r(&tt, &mut tm) };
    tm
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

pub fn short_date(t: i64, now: i64) -> String {
    let a = local(t);
    let b = local(now);
    let m = MONTHS[a.tm_mon.clamp(0, 11) as usize];
    if a.tm_year == b.tm_year {
        format!("{m} {}", a.tm_mday)
    } else {
        format!("{m} {}, {}", a.tm_mday, a.tm_year + 1900)
    }
}

/// "Today 14:02", "Yesterday 09:13", "Dec 12 14:02", "Mar 3, 2025".
pub fn date_time(t: i64, now: i64) -> String {
    let a = local(t);
    let b = local(now);
    let hm = format!("{:02}:{:02}", a.tm_hour, a.tm_min);
    let days = (b.tm_yday - a.tm_yday) + 365 * (b.tm_year - a.tm_year);
    if a.tm_year == b.tm_year && a.tm_yday == b.tm_yday {
        format!("Today {hm}")
    } else if days == 1 {
        format!("Yesterday {hm}")
    } else if a.tm_year == b.tm_year {
        format!("{} {} {hm}", MONTHS[a.tm_mon.clamp(0, 11) as usize], a.tm_mday)
    } else {
        format!("{} {}, {}", MONTHS[a.tm_mon.clamp(0, 11) as usize], a.tm_mday, a.tm_year + 1900)
    }
}
