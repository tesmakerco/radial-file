//! Thumbnails, loaded off the UI thread.
//!
//! Sources, in order: the shared freedesktop thumbnail cache (so anything
//! Nautilus has already thumbnailed, videos and PDFs included, shows up for
//! free), then decoding images ourselves, then a text excerpt for text and
//! code. Nothing is written to disk.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use md5::{Digest, Md5};
use tiny_skia::{IntSize, Pixmap};

use crate::scan::{Entry, Kind};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Size {
    /// Card and list rows (~40-60 device px).
    Small,
    /// Preview popup.
    Large,
}

impl Size {
    fn max_px(self) -> u32 {
        match self {
            Size::Small => 112,
            Size::Large => 720,
        }
    }
    fn cache_dirs(self) -> &'static [&'static str] {
        match self {
            Size::Small => &["normal", "large", "x-large"],
            Size::Large => &["xx-large", "x-large", "large", "normal"],
        }
    }
}

#[derive(Clone)]
pub enum Thumb {
    Image(Arc<Pixmap>),
    Text(Arc<Vec<String>>),
    None,
}

type Key = (PathBuf, Size);

struct Job {
    path: PathBuf,
    mtime: i64,
    size_bytes: u64,
    kind: Kind,
    size: Size,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    cv: Condvar,
    done: Mutex<HashMap<Key, Thumb>>,
}

pub struct Thumbs {
    shared: Arc<Shared>,
    requested: HashSet<Key>,
}

impl Thumbs {
    /// `wake` is called from a worker thread whenever a thumbnail is ready.
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Thumbs {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            done: Mutex::new(HashMap::new()),
        });
        let cache_root = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::places::home().join(".cache"))
            .join("thumbnails");
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 6);
        for _ in 0..n {
            let sh = shared.clone();
            let wake = wake.clone();
            let cache_root = cache_root.clone();
            std::thread::spawn(move || loop {
                let job = {
                    let mut q = sh.queue.lock().unwrap();
                    loop {
                        // Newest request first: it is what is on screen now.
                        if let Some(j) = q.pop_back() {
                            break j;
                        }
                        q = sh.cv.wait(q).unwrap();
                    }
                };
                let t = load(&cache_root, &job);
                sh.done.lock().unwrap().insert((job.path, job.size), t);
                wake();
            });
        }
        Thumbs { shared, requested: HashSet::new() }
    }

    /// The thumbnail if it is ready; otherwise queue it and return None.
    pub fn get(&mut self, e: &Entry, size: Size) -> Option<Thumb> {
        let key = (e.path.clone(), size);
        if let Some(t) = self.shared.done.lock().unwrap().get(&key) {
            return Some(t.clone());
        }
        if self.requested.insert(key) {
            let job = Job { path: e.path.clone(), mtime: e.mtime, size_bytes: e.size, kind: e.kind, size };
            self.shared.queue.lock().unwrap().push_back(job);
            self.shared.cv.notify_one();
        }
        None
    }

    pub fn pending(&self) -> usize {
        let done = self.shared.done.lock().unwrap();
        self.requested.iter().filter(|k| !done.contains_key(*k)).count()
    }
}

fn load(cache_root: &Path, job: &Job) -> Thumb {
    if let Some(t) = from_cache(cache_root, job) {
        return t;
    }
    // Reading a named pipe or a device could wait forever.
    if !std::fs::metadata(&job.path).is_ok_and(|m| m.is_file()) {
        return Thumb::None;
    }
    match job.kind {
        Kind::Image => decode_image(&job.path, job.size_bytes, job.size.max_px()).unwrap_or(Thumb::None),
        Kind::Pdf => pdf_page(&job.path, job.size.max_px()).unwrap_or(Thumb::None),
        Kind::Text | Kind::Code | Kind::Other if job.size == Size::Large => text_excerpt(&job.path).unwrap_or(Thumb::None),
        _ => Thumb::None,
    }
}

fn from_cache(cache_root: &Path, job: &Job) -> Option<Thumb> {
    let uri = crate::places::file_uri(&job.path);
    let hash = Md5::digest(uri.as_bytes());
    let name: String = hash.iter().map(|b| format!("{b:02x}")).collect::<String>() + ".png";
    for dir in job.size.cache_dirs() {
        let p = cache_root.join(dir).join(&name);
        let Ok(bytes) = std::fs::read(&p) else { continue };
        // Only trust it if it was made from this version of the file.
        if let Ok(reader) = png::Decoder::new(std::io::Cursor::new(&bytes)).read_info() {
            let stale = reader
                .info()
                .uncompressed_latin1_text
                .iter()
                .find(|t| t.keyword == "Thumb::MTime")
                .and_then(|t| t.text.trim().parse::<i64>().ok())
                .is_some_and(|m| m != job.mtime);
            if stale {
                continue;
            }
        }
        if let Ok(img) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) {
            return Some(to_thumb(img, job.size.max_px()));
        }
    }
    None
}

fn decode_image(path: &Path, size: u64, max: u32) -> Option<Thumb> {
    use image::ImageDecoder;
    if size > 120 * 1024 * 1024 {
        return None;
    }
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    reader.format()?; // unsupported formats (svg, heic, ...) are skipped
    let mut dec = reader.into_decoder().ok()?;
    let orient = dec.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(dec).ok()?;
    if let Some(o) = orient {
        img.apply_orientation(o);
    }
    Some(to_thumb(img, max))
}

/// First page of a PDF, rendered by poppler's `pdftoppm` if it is installed.
/// The page comes back on a pipe; nothing is written to disk.
fn pdf_page(path: &Path, max: u32) -> Option<Thumb> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return None;
    }
    let out = std::process::Command::new("pdftoppm")
        .args(["-png", "-f", "1", "-l", "1", "-singlefile", "-scale-to"])
        .arg(max.to_string())
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let img = image::load_from_memory_with_format(&out.stdout, image::ImageFormat::Png).ok()?;
    Some(to_thumb(img, max))
}

fn to_thumb(img: image::DynamicImage, max: u32) -> Thumb {
    let img = if img.width() > max || img.height() > max { img.thumbnail(max, max) } else { img };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut data = rgba.into_raw();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a < 255 {
            px[0] = ((px[0] as u16 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u16 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u16 * a + 127) / 255) as u8;
        }
    }
    match IntSize::from_wh(w, h).and_then(|s| Pixmap::from_vec(data, s)) {
        Some(p) => Thumb::Image(Arc::new(p)),
        None => Thumb::None,
    }
}

fn text_excerpt(path: &Path) -> Option<Thumb> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 6144];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.iter().filter(|&&b| b == 0).count() > 0 {
        return None; // binary
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<String> = text
        .lines()
        .take(40)
        .map(|l| {
            let l = l.replace('\t', "    ");
            l.chars().take(120).collect()
        })
        .collect();
    Some(Thumb::Text(Arc::new(lines)))
}
