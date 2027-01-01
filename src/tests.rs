//! Tests. Each makes its own small folder tree and removes it again.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::places::{file_uri, percent_decode};
use crate::scan::{kind_for, list_dir, Kind};
use crate::search::{query, Index};
use crate::theme::Theme;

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
}

#[test]
fn panels_stay_dark_whatever_the_theme() {
    for bg in [(255, 255, 255), (120, 90, 200), (0, 0, 0)] {
        let t = Theme::from((40, 40, 40), bg);
        assert!(t.bg.0.max(t.bg.1).max(t.bg.2) < 60, "{:?}", t.bg);
        assert!(t.accent.0 > 90, "{:?}", t.accent);
    }
}
