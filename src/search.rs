//! Type-to-search: a background index of everything under the current
//! folder, and name matching against it.
//!
//! The index is built breadth-first on its own thread, so shallow things are
//! findable at once and results fill in while you type. Nothing is stored.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::scan::{is_noise_dir, kind_for, now_secs, Entry};

const MAX_ITEMS: usize = 400_000;
const MAX_DEPTH: u16 = 14;
/// How many of the best matches each main folder shows beside itself.
pub const GROUP_HITS: usize = 4;
const LIST_HITS: usize = 300;

struct Item {
    path: PathBuf,
    name: String,
    lower: String,
    is_dir: bool,
    mtime: i64,
    size: u64,
    /// Which child of the root this is under (index into `tops`; 0 is the root itself).
    top: u32,
    depth: u16,
}

pub struct Index {
    items: Mutex<Vec<Item>>,
    tops: Mutex<Vec<PathBuf>>,
    done: AtomicBool,
    cancel: AtomicBool,
}

impl Index {
    pub fn start(root: PathBuf, hidden: bool) -> Arc<Index> {
        let ix = Arc::new(Index {
            items: Mutex::new(Vec::new()),
            tops: Mutex::new(vec![root.clone()]),
            done: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        });
        let me = ix.clone();
        std::thread::spawn(move || {
            me.walk(root, hidden);
            me.done.store(true, Ordering::Release);
        });
        ix
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub fn done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
    pub fn len(&self) -> usize {
        self.items.lock().unwrap().len()
    }

    fn walk(&self, root: PathBuf, hidden: bool) {
        let mut queue: VecDeque<(PathBuf, u32, u16)> = VecDeque::new();
        queue.push_back((root, 0, 0));
        let mut total = 0usize;
        while let Some((dir, top, depth)) = queue.pop_front() {
            if self.cancel.load(Ordering::Acquire) || total >= MAX_ITEMS {
                return;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let mut batch = Vec::new();
            for de in rd.flatten() {
                let name = de.file_name().to_string_lossy().into_owned();
                if !hidden && name.starts_with('.') {
                    continue;
                }
                // From the root, the kernel's pretend filesystems are noise.
                if depth == 0 && dir == Path::new("/") && matches!(name.as_str(), "proc" | "sys" | "dev" | "run" | "lost+found") {
                    continue;
                }
                let Ok(ft) = de.file_type() else { continue };
                let is_link = ft.is_symlink();
                let is_dir = ft.is_dir() || (is_link && path_is_dir(&de));
                let (mtime, size) = match de.metadata() {
                    Ok(m) => {
                        use std::os::unix::fs::MetadataExt;
                        (m.mtime(), m.len())
                    }
                    Err(_) => (0, 0),
                };
                let path = de.path();
                let my_top = if depth == 0 && is_dir {
                    let mut tops = self.tops.lock().unwrap();
                    tops.push(path.clone());
                    (tops.len() - 1) as u32
                } else {
                    top
                };
                // Symlinked folders are listed but not followed; build junk is not entered.
                if is_dir && !is_link && depth + 1 < MAX_DEPTH && !is_noise_dir(&name) {
                    queue.push_back((path.clone(), my_top, depth + 1));
                }
                batch.push(Item { path, lower: name.to_lowercase(), name, is_dir, mtime, size, top: my_top, depth: depth + 1 });
            }
            total += batch.len();
            self.items.lock().unwrap().append(&mut batch);
        }
    }
}

fn path_is_dir(de: &std::fs::DirEntry) -> bool {
    std::fs::metadata(de.path()).is_ok_and(|m| m.is_dir())
}

#[derive(Clone)]
pub struct Hit {
    pub entry: Entry,
    /// The folder it is in, relative to the folder being searched.
    pub rel: String,
}

#[derive(Default)]
pub struct Group {
    pub count: usize,
    /// The main folder's own name matches.
    pub own: bool,
    pub hits: Vec<Hit>,
}

#[derive(Default)]
pub struct Results {
    pub folders: Vec<Hit>,
    pub files: Vec<Hit>,
    pub total: usize,
    /// Matches under each child of the searched folder (keyed by its path;
    /// the searched folder's own path holds the files directly in it).
    pub groups: HashMap<PathBuf, Group>,
}

fn score(it: &Item, tokens: &[&str], now: i64) -> Option<f32> {
    let mut s = 0.0;
    for (k, t) in tokens.iter().enumerate() {
        let pos = it.lower.find(t)?;
        let w = if k == 0 { 1.0 } else { 0.5 };
        s += w * if it.lower == *t {
            100.0
        } else if pos == 0 {
            60.0
        } else if it.lower.as_bytes().get(pos - 1).is_some_and(|b| !b.is_ascii_alphanumeric()) {
            42.0
        } else {
            20.0
        };
    }
    s -= it.depth as f32 * 3.0;
    s -= (it.lower.len() as f32 * 0.15).min(8.0);
    let age = now - it.mtime;
    if age < 7 * 86400 {
        s += 10.0;
    } else if age < 30 * 86400 {
        s += 5.0;
    }
    Some(s)
}

pub fn query(index: &Index, root: &Path, q: &str) -> Results {
    let ql = q.to_lowercase();
    let tokens: Vec<&str> = ql.split_whitespace().collect();
    let mut res = Results::default();
    if tokens.is_empty() {
        return res;
    }
    let now = now_secs();
    let items = index.items.lock().unwrap();
    let tops = index.tops.lock().unwrap().clone();
    let mut scored: Vec<(f32, usize)> = items.iter().enumerate().filter_map(|(i, it)| score(it, &tokens, now).map(|s| (s, i))).collect();
    scored.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    res.total = scored.len();
    for &(_, i) in &scored {
        let it = &items[i];
        let g = res.groups.entry(tops[it.top as usize].clone()).or_default();
        g.count += 1;
        let is_top_itself = it.depth == 1 && it.is_dir;
        if is_top_itself {
            g.own = true;
        }
        let want_group = !is_top_itself && g.hits.len() < GROUP_HITS;
        let list = if it.is_dir { &res.folders } else { &res.files };
        let want_list = list.len() < LIST_HITS;
        if !want_group && !want_list {
            continue;
        }
        let rel = it.path.parent().and_then(|p| p.strip_prefix(root).ok()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let hit = Hit {
            entry: Entry {
                name: it.name.clone(),
                path: it.path.clone(),
                is_dir: it.is_dir,
                is_link: false,
                hidden: it.name.starts_with('.'),
                mtime: it.mtime,
                size: it.size,
                kind: kind_for(&it.name, it.is_dir),
            },
            rel,
        };
        if want_group {
            res.groups.get_mut(&tops[it.top as usize]).unwrap().hits.push(hit.clone());
        }
        if want_list {
            if it.is_dir { res.folders.push(hit) } else { res.files.push(hit) }
        }
    }
    res
}
