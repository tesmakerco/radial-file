//! Filesystem scanning: directory listings with the metadata the layout needs,
//! cached per path and fetched in parallel when several are wanted at once.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Entries stat'ed per directory. Larger folders are still counted, but only
/// the first this-many are considered for display.
const MAX_STAT: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Dir,
    Image,
    Video,
    Audio,
    Pdf,
    Doc,
    Sheet,
    Slides,
    Archive,
    Code,
    Text,
    Exec,
    DiskImage,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_link: bool,
    pub hidden: bool,
    /// Modification time, unix seconds.
    pub mtime: i64,
    pub size: u64,
    pub kind: Kind,
}

#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Number of entries in the directory, including ones past `MAX_STAT`.
    pub total: usize,
    pub error: Option<String>,
}

impl Listing {
    pub fn dirs(&self, hidden: bool) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.is_dir && (hidden || !e.hidden))
    }
    pub fn files(&self, hidden: bool) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| !e.is_dir && (hidden || !e.hidden))
    }
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn mtime_of(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn kind_for(name: &str, is_dir: bool) -> Kind {
    if is_dir {
        return Kind::Dir;
    }
    let ext = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => return Kind::Other,
    };
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "avif" | "heic" | "tif" | "tiff"
        | "ico" | "jxl" | "xcf" | "kra" | "psd" => Kind::Image,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv" | "flv" | "ts" | "mpg" | "mpeg" => {
            Kind::Video
        }
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" => Kind::Audio,
        "pdf" | "epub" | "djvu" => Kind::Pdf,
        "doc" | "docx" | "odt" | "rtf" | "pages" => Kind::Doc,
        "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers" => Kind::Sheet,
        "ppt" | "pptx" | "odp" | "key" => Kind::Slides,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "zst" | "bz2" | "7z" | "rar" | "lz4" | "deb"
        | "rpm" | "pkg" => Kind::Archive,
        "rs" | "py" | "js" | "ts_" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cc" | "go"
        | "java" | "kt" | "rb" | "lua" | "sh" | "fish" | "zsh" | "bash" | "html" | "css"
        | "scss" | "json" | "toml" | "yaml" | "yml" | "xml" | "sql" | "qml" | "nix" | "zig"
        | "swift" | "cs" | "php" | "gradle" | "kts" | "conf" | "ini" | "cfg" | "lock" => Kind::Code,
        "txt" | "md" | "markdown" | "log" | "org" | "rst" | "tex" | "nfo" => Kind::Text,
        "appimage" | "exe" | "bin" | "run" | "x86_64" | "apk" | "msi" => Kind::Exec,
        "iso" | "img" | "qcow2" | "vdi" | "vmdk" | "raw" => Kind::DiskImage,
        _ => Kind::Other,
    }
}

pub fn list_dir(path: &Path) -> Listing {
    let rd = match fs::read_dir(path) {
        Ok(rd) => rd,
        Err(e) => return Listing { entries: vec![], total: 0, error: Some(e.to_string()) },
    };
    let mut entries = Vec::new();
    let mut total = 0usize;
    for de in rd.flatten() {
        total += 1;
        if entries.len() >= MAX_STAT {
            continue;
        }
        let name = de.file_name().to_string_lossy().into_owned();
        let p = de.path();
        let ft = match de.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        let is_link = ft.is_symlink();
        // Follow symlinks for type/size/mtime so linked folders behave like folders.
        let meta = if is_link { fs::metadata(&p) } else { de.metadata() };
        let (is_dir, mtime, size) = match meta {
            Ok(m) => (m.is_dir(), mtime_of(&m), m.len()),
            Err(_) => (false, 0, 0), // dangling link
        };
        let hidden = name.starts_with('.');
        let kind = if !is_dir && !is_link && ft.is_file() {
            let k = kind_for(&name, false);
            if k == Kind::Other && is_executable(&de) { Kind::Exec } else { k }
        } else {
            kind_for(&name, is_dir)
        };
        entries.push(Entry { name, path: p, is_dir, is_link, hidden, mtime, size, kind });
    }
    Listing { entries, total, error: None }
}

fn is_executable(de: &fs::DirEntry) -> bool {
    use std::os::unix::fs::PermissionsExt;
    de.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// Folders that are never worth opening up automatically: build output,
/// dependency trees, VCS internals. They are still drawn as bubbles.
pub fn is_noise_dir(name: &str) -> bool {
    matches!(
        name,
        "node_modules"
            | "target"
            | ".git"
            | "__pycache__"
            | ".venv"
            | "venv"
            | "build"
            | "dist"
            | ".gradle"
            | "vendor"
            | ".cache"
            | "lost+found"
            | "steamapps"
            | "compatdata"
            | "shadercache"
            | ".tox"
            | ".mypy_cache"
            | ".pytest_cache"
            | ".next"
            | "out"
            | "obj"
    )
}

/// Caching directory scanner. Cheap to clone; clones share the cache.
#[derive(Clone, Default)]
pub struct Scanner {
    cache: Arc<Mutex<HashMap<PathBuf, Arc<Listing>>>>,
}

impl Scanner {
    pub fn get(&self, path: &Path) -> Arc<Listing> {
        if let Some(l) = self.cache.lock().unwrap().get(path) {
            return l.clone();
        }
        let l = Arc::new(list_dir(path));
        self.cache.lock().unwrap().insert(path.to_path_buf(), l.clone());
        l
    }

    pub fn cached(&self, path: &Path) -> bool {
        self.cache.lock().unwrap().contains_key(path)
    }

    /// Scan several directories in parallel and cache the results.
    pub fn prefetch(&self, paths: &[PathBuf]) {
        let todo: Vec<&PathBuf> = paths.iter().filter(|p| !self.cached(p)).collect();
        if todo.is_empty() {
            return;
        }
        if todo.len() == 1 {
            self.get(todo[0]);
            return;
        }
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(12);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..workers.min(todo.len()) {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(p) = todo.get(i) else { break };
                    let l = Arc::new(list_dir(p));
                    self.cache.lock().unwrap().insert((*p).clone(), l);
                });
            }
        });
    }
}
