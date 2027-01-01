//! Tests. Each makes its own small folder tree and removes it again.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::places::{file_uri, percent_decode};
use crate::scan::{kind_for, list_dir, Kind};
use crate::search::{query, Index};
use crate::text::Fonts;
use crate::theme::Theme;
use crate::thumbs::Thumbs;
use crate::ui::{Cmd, Ui, BTN_LEFT, BTN_RIGHT};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str, files: &[&str]) -> Tree {
        let root = std::env::temp_dir().join(format!("radial-file-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for f in files {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x").unwrap();
        }
        Tree(root)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn indexed(root: &Path, hidden: bool) -> std::sync::Arc<Index> {
    let ix = Index::start(root.to_path_buf(), hidden);
    let t = Instant::now();
    while !ix.done() {
        assert!(t.elapsed() < Duration::from_secs(10), "the index never finished");
        std::thread::sleep(Duration::from_millis(2));
    }
    ix
}

#[test]
fn addresses_survive_a_round_trip() {
    let uri = file_uri(Path::new("/a b/50% é#?.txt"));
    assert_eq!(uri, "file:///a%20b/50%25%20%C3%A9%23%3F.txt");
    assert_eq!(percent_decode(&uri), "file:///a b/50% é#?.txt");
    assert_eq!(percent_decode("odd%zz%4"), "odd%zz%4");
}

#[test]
fn kinds() {
    assert_eq!(kind_for("Photo.JPG", false), Kind::Image);
    assert_eq!(kind_for("photo.jpg", true), Kind::Dir);
    assert_eq!(kind_for(".png", false), Kind::Other);
}

#[test]
fn listing_knows_hidden_and_broken_links() {
    let t = Tree::new("list", &["a/x.txt", "b.txt", ".secret"]);
    std::os::unix::fs::symlink("nowhere", t.0.join("broken")).unwrap();
    let l = list_dir(&t.0);
    assert_eq!((l.total, l.dirs(false).count()), (4, 1));
    assert_eq!((l.files(false).count(), l.files(true).count()), (2, 3));
    assert!(list_dir(&t.0.join("missing")).error.is_some());
}

#[test]
fn search_ranks_and_skips() {
    let t = Tree::new("search", &["trips/lake/boat.txt", "trips/old boat plan.txt", "node_modules/boat.js", ".x/boat"]);
    // Would go round for ever if links were followed.
    std::os::unix::fs::symlink(&t.0, t.0.join("trips/loop")).unwrap();
    let r = query(&indexed(&t.0, false), &t.0, "BOAT");
    let names: Vec<&str> = r.files.iter().map(|h| h.entry.name.as_str()).collect();
    assert_eq!(names, ["boat.txt", "old boat plan.txt"]);
    assert_eq!(r.files[0].rel, "trips/lake");
    assert_eq!(r.groups[&t.0.join("trips")].count, 2);
    assert_eq!(query(&indexed(&t.0, true), &t.0, "boat").total, 3);
    assert_eq!(query(&indexed(&t.0, false), &t.0, "plan old").total, 1);
    assert_eq!(query(&indexed(&t.0, false), &t.0, "  ").total, 0);
    let r = query(&indexed(&t.0, false), &t.0, "loop");
    assert_eq!((r.folders.len(), r.files.len()), (1, 0), "a linked folder is a folder");
}

fn app(root: &Path, w: f32, h: f32, now: Instant) -> Ui {
    let fonts = std::sync::Arc::new(Fonts::load().unwrap());
    let mut ui = Ui::new(fonts, Thumbs::new(std::sync::Arc::new(|| {})), root.to_path_buf(), false, 0.5, None);
    ui.resize(w, h, now);
    ui
}

/// Types into the search bar and waits for the whole index.
fn search(ui: &mut Ui, text: &str, now: Instant) -> Instant {
    ui.key_text(text, now);
    let t = Instant::now();
    while !ui.search.as_ref().unwrap().index.done() {
        assert!(t.elapsed() < Duration::from_secs(10), "the index never finished");
        std::thread::sleep(Duration::from_millis(2));
    }
    let later = now + Duration::from_secs(2);
    ui.tick(later);
    later
}

#[test]
fn double_click_goes_into_a_folder_once() {
    let t = Tree::new("double", &["a/b/c.txt"]);
    let now = Instant::now();
    let mut ui = app(&t.0, 1600.0, 1000.0, now);
    let at = now + Duration::from_secs(2);
    let n = ui.layout.as_ref().unwrap().nodes.iter().find(|n| n.path == t.0.join("a")).unwrap();
    let (x, y) = (n.x, n.y);
    ui.click(x, y, BTN_LEFT, at);
    assert_eq!(ui.root, t.0.join("a"));
    assert!(matches!(ui.click(x, y, BTN_LEFT, at + Duration::from_millis(120)), Cmd::Nothing));
    assert_eq!(ui.root, t.0.join("a"));
}

#[test]
fn right_click_opens_a_folder_in_the_search_results() {
    let t = Tree::new("right", &["a/boats/x.txt", "b/boat.txt"]);
    let now = Instant::now();
    let mut ui = app(&t.0, 1600.0, 1000.0, now);
    let at = search(&mut ui, "boat", now);
    ui.key_enter(at);
    let want = t.0.join("a/boats").into_os_string();
    let found = (0..125).flat_map(|y| (0..200).map(move |x| (x as f32 * 8.0, y as f32 * 8.0))).any(|(x, y)| matches!(ui.click(x, y, BTN_RIGHT, at), Cmd::OpenAndQuit(p) if p == want));
    assert!(found);
}

#[test]
fn names_that_are_not_utf8_open() {
    use std::os::unix::ffi::OsStrExt;
    let t = Tree::new("bytes", &["a/x.txt"]);
    let p = t.0.join("a").join(std::ffi::OsStr::from_bytes(b"odd\xff.txt"));
    fs::write(&p, "x").unwrap();
    let now = Instant::now();
    let mut ui = app(&t.0, 1600.0, 1000.0, now);
    let at = search(&mut ui, "odd", now);
    assert!(matches!(ui.key_enter(at), Cmd::OpenAndQuit(o) if o == p));
}

#[test]
fn arrow_keys_work_on_a_tiny_screen() {
    let t = Tree::new("tiny", &["a/boat 1.txt", "a/boat 2.txt", "a/boat 3.txt"]);
    let now = Instant::now();
    let mut ui = app(&t.0, 400.0, 200.0, now);
    let at = search(&mut ui, "boat", now);
    ui.key_enter(at);
    for d in [1, 1, 1, -1, -1] {
        ui.key_nav(0, d);
    }
    assert_eq!(ui.search.as_ref().unwrap().sel, (1, 0));
}

#[test]
fn panels_stay_dark_whatever_the_theme() {
    for bg in [(255, 255, 255), (120, 90, 200), (0, 0, 0)] {
        let t = Theme::from((40, 40, 40), bg);
        assert!(t.bg.0.max(t.bg.1).max(t.bg.2) < 60, "{:?}", t.bg);
        assert!(t.accent.0 > 90, "{:?}", t.accent);
    }
}
