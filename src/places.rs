//! Pinned folders (GTK bookmarks, the ones Nautilus shows in its sidebar)
//! and mounted drives, for the dock.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum PlaceKind {
    Pinned,
    Drive,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub label: String,
    /// Local path to browse, if the place is reachable as a local folder.
    pub path: Option<PathBuf>,
    /// URI handed to the opener when there is no local path (sftp:// etc).
    pub uri: String,
    pub kind: PlaceKind,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// file:// URI for a path, percent-encoded the way the thumbnail spec expects.
pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &c in path.as_os_str().as_bytes() {
        let keep = c.is_ascii_alphanumeric() || b"/-_.~!$&'()*+,;=:@".contains(&c);
        if keep {
            s.push(c as char);
        } else {
            s.push_str(&format!("%{c:02X}"));
        }
    }
    s
}

/// Map an sftp:// bookmark to its gvfs FUSE path when that share is mounted.
fn gvfs_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("sftp://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (user, host) = match authority.split_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host, None),
    };
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let mut name = format!("sftp:host={host}");
    if let Some(p) = port {
        name.push_str(&format!(",port={p}"));
    }
    if let Some(u) = user {
        name.push_str(&format!(",user={u}"));
    }
    let p = PathBuf::from(runtime).join("gvfs").join(name).join(percent_decode(path));
    p.is_dir().then_some(p)
}

pub fn bookmarks() -> Vec<Place> {
    let mut out = Vec::new();
    let Ok(text) = fs::read_to_string(config_home().join("gtk-3.0/bookmarks")) else {
        return out;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (uri, label) = match line.split_once(' ') {
            Some((u, l)) => (u, Some(l.trim().to_string())),
            None => (line, None),
        };
        let path = if let Some(p) = uri.strip_prefix("file://") {
            Some(PathBuf::from(percent_decode(p)))
        } else {
            gvfs_path(uri)
        };
        let label = label.unwrap_or_else(|| {
            let tail = uri.trim_end_matches('/').rsplit('/').next().unwrap_or(uri);
            percent_decode(tail)
        });
        out.push(Place { label, path, uri: uri.to_string(), kind: PlaceKind::Pinned });
    }
    out
}

fn unescape_mount(s: &str) -> String {
    // /proc/self/mountinfo escapes space, tab, newline and backslash as \ooo.
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() {
            let oct = std::str::from_utf8(&b[i + 1..i + 4]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(oct, 8) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Mounted block devices worth browsing: the root filesystem plus anything on
/// another device (external disks, SD cards), skipping boot/EFI partitions and
/// extra btrfs subvolumes of the root disk.
pub fn drives() -> Vec<Place> {
    let mut out = vec![Place {
        label: "Computer".into(),
        path: Some(PathBuf::from("/")),
        uri: "file:///".into(),
        kind: PlaceKind::Drive,
    }];
    let Ok(text) = fs::read_to_string("/proc/self/mountinfo") else { return out };
    let mut root_dev = String::new();
    let mut mounts = Vec::new();
    for line in text.lines() {
        let Some((pre, post)) = line.split_once(" - ") else { continue };
        let pre: Vec<&str> = pre.split(' ').collect();
        let post: Vec<&str> = post.split(' ').collect();
        if pre.len() < 5 || post.len() < 2 {
            continue;
        }
        let dev_id = pre[2].to_string();
        let target = unescape_mount(pre[4]);
        let fstype = post[0];
        let source = post[1];
        if target == "/" {
            root_dev = dev_id.clone();
        }
        mounts.push((dev_id, target, fstype.to_string(), source.to_string()));
    }
    let home = home();
    for (dev_id, target, fstype, source) in mounts {
        if target == "/" || !source.starts_with("/dev/") || dev_id == root_dev {
            continue;
        }
        if matches!(fstype.as_str(), "swap" | "squashfs" | "iso9660_") {
            continue;
        }
        let skip_prefixes = ["/boot", "/efi", "/var", "/srv", "/root", "/usr", "/opt", "/snap", "/tmp"];
        if skip_prefixes.iter().any(|p| target == *p || target.starts_with(&format!("{p}/"))) {
            continue;
        }
        let tp = PathBuf::from(&target);
        if tp == home || home.starts_with(&tp) {
            continue; // separate /home partition: Home already covers it
        }
        // A btrfs subvolume of the root disk shows a different dev id; compare sources too.
        if out.iter().any(|p| p.path.as_deref() == Some(tp.as_path())) {
            continue;
        }
        let label = tp
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| target.clone());
        out.push(Place { label, path: Some(tp), uri: format!("file://{target}"), kind: PlaceKind::Drive });
    }
    // Drop btrfs subvolumes that share the root's block device.
    let root_src = root_source();
    if let Some(rs) = root_src {
        out.retain(|p| {
            p.path.as_deref() == Some(Path::new("/")) || mount_source(p.path.as_deref()) != Some(rs.clone())
        });
    }
    out
}

fn root_source() -> Option<String> {
    mount_source(Some(Path::new("/")))
}

fn mount_source(target: Option<&Path>) -> Option<String> {
    let target = target?;
    let text = fs::read_to_string("/proc/self/mountinfo").ok()?;
    for line in text.lines() {
        let (pre, post) = line.split_once(" - ")?;
        let pre: Vec<&str> = pre.split(' ').collect();
        let post: Vec<&str> = post.split(' ').collect();
        if pre.len() >= 5 && post.len() >= 2 && Path::new(&unescape_mount(pre[4])) == target {
            return Some(post[1].to_string());
        }
    }
    None
}
