//! radial-file: a transparent, full-screen radial file explorer for
//! Wayland. By default it is a wlr-layer-shell overlay on one display, over
//! whatever is already there; on Hyprland it hides while its workspace is
//! away. `--window` makes it an ordinary full-screen window instead.

mod layout;
mod mist;
mod places;
mod render;
mod scan;
mod search;
#[cfg(test)]
mod tests;
mod text;
mod theme;
mod thumbs;
mod ui;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_touch, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{self, EventLoop},
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
        touch::TouchHandler,
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tiny_skia::{Pixmap, PixmapMut};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1},
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

use render::Renderer;
use text::Fonts;
use thumbs::Thumbs;
use ui::{Cmd, Ui, BTN_LEFT};

const HELP: &str = "\
radial-file — a transparent, full-screen radial file explorer

USAGE: radial-file [OPTIONS] [FOLDER]

Opens as a transparent overlay on the focused display, showing FOLDER
(default: home) as bubbles: subfolders beside their parent, recent files in cards.

  click a folder bubble      go into it        Back (bottom bar)         back, or up
  click a file               preview it        double-click a file       open it and close
  click \"N more\"             list every file   right-click               open in your file manager
  Esc                        back, then close  Backspace / Alt+Left      back
  click empty space          close             X in the bar              close
  Alt+Up                     up                Alt+Home                  home
  Ctrl+H                     hidden files
  Root (bottom bar / path)   the whole computer: /tmp, /mnt, other drives
  type /tmp or ~/x + Enter   go straight to that folder
  just type                  search everything under this folder (or filter an
                             open file list); Enter lists matches, Enter again opens

OPTIONS
  --hidden            start with hidden files shown
  --halo <0..1>       how dark the soft halo around folders and files gets
                      (default 0.86; 0 turns it off)
  --dim <0..1>        darken the whole screen behind, except the bar
                      (default 0.72; 0 leaves it clear)
  --depth <n>         never go deeper than n levels (default: decided by screen size)
  --accent <#rrggbb>  accent colour (default: the opposite of your theme's accent)
  --window            be an ordinary full-screen window instead of a transparent
                      overlay (also used when the compositor has no layer-shell)
  --opener <cmd>      program used to open files (default: xdg-open)
  --no-toggle         do not close an already-open instance instead of starting

TESTING (no compositor needed)
  --render <out.png>  draw one frame to a PNG instead of opening the overlay
  --size <WxH>        logical size for --render (default 1600x1000)
  --scale <f>         output scale for --render (default 1.6)
  --click <x,y>       click at a logical position before rendering (repeatable)
  --type <text>       type text (search, or filter an open list)
  --key <name>        press enter, esc, backspace, down, up or tab
  --dblclick <x,y>    double-click (prints what would be opened)
  --rclick <x,y>      right-click (prints what would be opened)
  --hover <x,y>       hover a position before rendering
  --at <ms>           render <ms> after the last action instead of at rest
  --print             print layout statistics and timing
";

struct Args {
    root: PathBuf,
    hidden: bool,
    dim: f32,
    halo: f32,
    depth: Option<usize>,
    opener: String,
    toggle: bool,
    render: Option<PathBuf>,
    size: (f32, f32),
    scale: f32,
    actions: Vec<(String, f32, f32)>,
    at: Option<u64>,
    print: bool,
    accent: Option<String>,
    window: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        root: places::home(),
        hidden: false,
        dim: 0.72,
        halo: 0.86,
        depth: None,
        opener: "xdg-open".into(),
        toggle: true,
        render: None,
        size: (1600.0, 1000.0),
        scale: 1.6,
        actions: vec![],
        at: None,
        print: false,
        accent: None,
        window: false,
    };
    let mut it = std::env::args().skip(1);
    let xy = |s: Option<String>| -> Result<(f32, f32), String> {
        let s = s.ok_or("missing x,y")?;
        let (x, y) = s.split_once(',').ok_or("expected x,y")?;
        Ok((x.trim().parse().map_err(|_| "bad x")?, y.trim().parse().map_err(|_| "bad y")?))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("radial-file {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--hidden" => a.hidden = true,
            "--halo" => a.halo = it.next().and_then(|v| v.parse::<f32>().ok()).ok_or("--halo needs a number")?.clamp(0.0, 0.95),
            "--dim" => a.dim = it.next().and_then(|v| v.parse().ok()).ok_or("--dim needs a number")?,
            "--depth" => a.depth = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--depth needs a number")?),
            "--accent" => a.accent = Some(it.next().ok_or("--accent needs a colour like #ca7d2a")?),
            "--opener" => a.opener = it.next().ok_or("--opener needs a command")?,
            "--no-toggle" => a.toggle = false,
            "--overlay" => a.window = false,
            "--window" => a.window = true,
            "--render" => a.render = Some(PathBuf::from(it.next().ok_or("--render needs a file")?)),
            "--size" => {
                let v = it.next().ok_or("--size needs WxH")?;
                let (w, h) = v.split_once('x').ok_or("--size needs WxH")?;
                a.size = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
            }
            "--scale" => a.scale = it.next().and_then(|v| v.parse().ok()).ok_or("--scale needs a number")?,
            "--click" | "--dblclick" | "--rclick" | "--hover" => {
                let (x, y) = xy(it.next())?;
                a.actions.push((arg.trim_start_matches("--").to_string(), x, y));
            }
            "--type" => a.actions.push((format!("type:{}", it.next().ok_or("--type needs text")?), 0.0, 0.0)),
            "--key" => a.actions.push((format!("key:{}", it.next().ok_or("--key needs enter, esc, backspace, down, up or tab")?), 0.0, 0.0)),
            "--at" => a.at = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--at needs milliseconds")?),
            "--print" => a.print = true,
            s if s.starts_with('-') => return Err(format!("unknown option {s} (see --help)")),
            s => {
                let p = PathBuf::from(s);
                let p = if p.is_absolute() { p } else { std::env::current_dir().map_err(|e| e.to_string())?.join(p) };
                if !p.is_dir() {
                    return Err(format!("{} is not a folder", p.display()));
                }
                a.root = p;
            }
        }
    }
    a.dim = a.dim.clamp(0.0, 0.95);
    Ok(a)
}

fn main() {
    // Exit quietly if stdout is a closed pipe (e.g. `--print | head`).
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("radial-file: {e}");
            std::process::exit(2);
        }
    };
    // Any testing flag keeps us off the screen: only a plain launch opens the overlay.
    let offscreen = args.render.is_some() || args.print || args.at.is_some() || !args.actions.is_empty();
    let result = if offscreen {
        render_offscreen(&args)
    } else {
        run(&args)
    };
    if let Err(e) = result {
        eprintln!("radial-file: {e}");
        std::process::exit(1);
    }
}

fn open_target(opener: &str, target: &std::ffi::OsStr) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let r = Command::new(opener)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Err(e) = r {
        eprintln!("radial-file: could not run {opener}: {e}");
    }
}

// ---- single instance: launching again closes the open one ---------------------

fn pid_file() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("radial-file.pid"))
}

/// If another instance is running, ask it to quit and return true.
fn close_other_instance() -> bool {
    let Some(pf) = pid_file() else { return false };
    let Ok(s) = std::fs::read_to_string(&pf) else { return false };
    let Ok(pid) = s.trim().parse::<i32>() else { return false };
    if pid == std::process::id() as i32 {
        return false;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if !comm.trim().starts_with("radial-file") {
        return false;
    }
    unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
}

struct PidGuard(Option<PathBuf>);
impl PidGuard {
    fn claim() -> PidGuard {
        let pf = pid_file();
        if let Some(p) = &pf {
            let _ = std::fs::write(p, std::process::id().to_string());
        }
        PidGuard(pf)
    }
}
impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            if std::fs::read_to_string(p).is_ok_and(|s| s.trim() == std::process::id().to_string()) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

// ---- offscreen rendering for tests and screenshots ------------------------------

fn render_offscreen(args: &Args) -> Result<(), String> {
    let t0 = Instant::now();
    let fonts = Arc::new(Fonts::load()?);
    let font_ms = t0.elapsed().as_secs_f32() * 1000.0;
    let thumbs = Thumbs::new(Arc::new(|| {}));
    let mut ui = Ui::new(fonts, thumbs, args.root.clone(), args.hidden, args.dim, args.depth);
    ui.halo = args.halo;
    ui.theme = theme::Theme::load(args.accent.as_deref());
    let (w, h) = args.size;
    let start = Instant::now();
    ui.opened_at = start;
    ui.resize(w, h, start);
    let mut last = start;
    let mut clock = start + Duration::from_secs(2);
    for (kind, x, y) in &args.actions {
        match kind.as_str() {
            "hover" => {
                ui.motion(*x, *y);
            }
            "rclick" => {
                if let Cmd::OpenAndQuit(t) = ui.click(*x, *y, ui::BTN_RIGHT, clock) {
                    println!("would open: {}", t.display());
                }
                last = clock;
            }
            "click" | "dblclick" => {
                let clicks = if kind == "dblclick" { 2 } else { 1 };
                for c in 0..clicks {
                    let at = clock + Duration::from_millis(c * 120);
                    match ui.click(*x, *y, BTN_LEFT, at) {
                        Cmd::OpenAndQuit(t) => println!("would open: {}", t.display()),
                        Cmd::Quit => println!("would close"),
                        _ => {}
                    }
                    last = at;
                }
                ui.motion(*x, *y);
            }
            k if k.starts_with("type:") => {
                ui.key_text(&k[5..], clock);
                ui.search_settle(clock);
                last = clock;
            }
            k if k.starts_with("key:") => {
                let cmd = match &k[4..] {
                    "enter" => ui.key_enter(clock),
                    "esc" => ui.key_escape(clock),
                    "backspace" => ui.key_backspace(clock),
                    "down" => ui.key_nav(0, 1),
                    "up" => ui.key_nav(0, -1),
                    "tab" => ui.key_nav(1, 0),
                    _ => Cmd::Nothing,
                };
                match cmd {
                    Cmd::OpenAndQuit(t) => println!("would open: {}", t.display()),
                    Cmd::Quit => println!("would close"),
                    _ => {}
                }
                ui.search_settle(clock);
                last = clock;
            }
            _ => {}
        }
        clock += Duration::from_secs(2);
    }
    if args.print {
        if let Some(l) = &ui.layout {
            println!("{}", layout::describe(l));
        }
        println!("fonts {font_ms:.1} ms, last layout {:.1} ms", ui.build_ms);
    }
    let Some(out) = &args.render else { return Ok(()) };
    let at = match args.at {
        Some(ms) => last + Duration::from_millis(ms),
        None => last + Duration::from_secs(5),
    };
    let s = args.scale;
    let (bw, bh) = ((w * s).round() as u32, (h * s).round() as u32);
    let mut overlay = Pixmap::new(bw, bh).ok_or("bad size")?;
    let mut r = Renderer::default();
    // First pass queues thumbnails; wait for them, then draw for real.
    r.draw(&mut ui, &mut overlay.as_mut(), s, at);
    let wait = Instant::now();
    while ui.thumbs.pending() > 0 && wait.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(20));
    }
    r.draw(&mut ui, &mut overlay.as_mut(), s, at);
    let t = Instant::now();
    r.draw(&mut ui, &mut overlay.as_mut(), s, at);
    if args.print {
        println!("frame {:.1} ms at {bw}x{bh}", t.elapsed().as_secs_f32() * 1000.0);
    }
    // Composite over a stand-in desktop so transparency is visible.
    let mut bg = Pixmap::new(bw, bh).ok_or("bad size")?;
    let grad = tiny_skia::LinearGradient::new(
        tiny_skia::Point::from_xy(0.0, 0.0),
        tiny_skia::Point::from_xy(bw as f32, bh as f32),
        vec![
            tiny_skia::GradientStop::new(0.0, tiny_skia::Color::from_rgba8(38, 52, 84, 255)),
            tiny_skia::GradientStop::new(1.0, tiny_skia::Color::from_rgba8(92, 70, 60, 255)),
        ],
        tiny_skia::SpreadMode::Pad,
        tiny_skia::Transform::identity(),
    );
    let mut paint = tiny_skia::Paint::default();
    if let Some(g) = grad {
        paint.shader = g;
    }
    bg.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, bw as f32, bh as f32).unwrap(), &paint, tiny_skia::Transform::identity(), None);
    bg.draw_pixmap(0, 0, overlay.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
    bg.save_png(out).map_err(|e| e.to_string())?;
    println!("wrote {}", out.display());
    Ok(())
}

// ---- Wayland ----------------------------------------------------------------------

fn run(args: &Args) -> Result<(), String> {
    if args.toggle && close_other_instance() {
        return Ok(());
    }
    let _pid = PidGuard::claim();

    // Fonts load on a thread while we talk to the compositor.
    let fonts_job = std::thread::spawn(Fonts::load);

    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland session: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).map_err(|_| "wl_compositor missing")?;
    let shm = Shm::bind(&globals, &qh).map_err(|_| "wl_shm missing")?;
    let frac_mgr: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, ()).ok();

    let surface = compositor.create_surface(&qh);
    let mut xdg_shell = None;
    // A transparent overlay if the compositor can do one, else a window.
    let layer_shell = if args.window { None } else { LayerShell::bind(&globals, &qh).ok() };
    let shell = if let Some(layer_shell) = layer_shell {
        let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("radial-file"), None);
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        // 0: stay out of the bar's reserved strip, so the bar stays visible and usable.
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.set_size(0, 0);
        Shell::Layer(layer)
    } else {
        // A normal window, full screen on the display it opens on. The
        // compositor keeps it on that workspace and can close it itself.
        let xdg = XdgShell::bind(&globals, &qh).map_err(|_| "xdg_wm_base missing")?;
        let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
        window.set_title("radial-file");
        window.set_app_id("radial-file");
        window.set_fullscreen(None);
        xdg_shell = Some(xdg);
        Shell::Window(window)
    };
    let (frac, viewport) = match (&frac_mgr, &viewporter) {
        (Some(fm), Some(vp)) => (
            Some(fm.get_fractional_scale(shell.wl_surface(), &qh, ())),
            Some(vp.get_viewport(shell.wl_surface(), &qh, ())),
        ),
        _ => (None, None),
    };
    shell.commit();

    let format = if shm.formats().contains(&wl_shm::Format::Abgr8888) {
        wl_shm::Format::Abgr8888
    } else {
        wl_shm::Format::Argb8888
    };
    let pool = SlotPool::new(1920 * 1080 * 4, &shm).map_err(|e| e.to_string())?;

    let mut event_loop: EventLoop<App> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let (tx, rx) = calloop::channel::channel::<()>();
    let tx = Mutex::new(tx);
    let thumbs = Thumbs::new(Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    }));
    event_loop
        .handle()
        .insert_source(rx, |_, _, app: &mut App| app.request_redraw())
        .map_err(|e| e.to_string())?;
    // An overlay is tied to a display, not a workspace. On Hyprland, follow
    // workspace changes ourselves: hide when its workspace is left, come
    // back when it is shown again.
    if matches!(shell, Shell::Layer(_)) {
        let (vtx, vrx) = calloop::channel::channel::<bool>();
        hypr_watch(vtx);
        event_loop
            .handle()
            .insert_source(vrx, |ev, _, app: &mut App| {
                if let calloop::channel::Event::Msg(v) = ev {
                    app.set_visible(v);
                }
            })
            .map_err(|e| e.to_string())?;
    }

    let fonts = Arc::new(fonts_job.join().map_err(|_| "font loading crashed")??);
    let mut ui = Ui::new(fonts, thumbs, args.root.clone(), args.hidden, args.dim, args.depth);
    ui.halo = args.halo;
    ui.theme = theme::Theme::load(args.accent.as_deref());

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        shm,
        shell,
        _xdg_shell: xdg_shell,
        pool,
        format,
        scratch: None,
        _frac: frac,
        viewport,
        _frac_mgr: frac_mgr,
        _viewporter: viewporter,
        scale: 1.0,
        frac_seen: false,
        width: 0,
        height: 0,
        configured: false,
        ui,
        renderer: Renderer::default(),
        pointer: None,
        keyboard: None,
        touch: None,
        cursor: CursorIcon::Default,
        mods: Modifiers::default(),
        touch_state: None,
        frame_pending: false,
        hidden: false,
        kb_exclusive: true,
        dirty: false,
        exit: false,
        open: None,
        qh: qh.clone(),
        conn: conn.clone(),
    };
    WaylandSource::new(conn.clone(), event_queue)
        .insert(event_loop.handle())
        .map_err(|e| e.to_string())?;

    while !app.exit {
        let ready = app.dirty && !app.frame_pending && !app.hidden;
        let timeout = if ready { Some(Duration::ZERO) } else { None };
        event_loop.dispatch(timeout, &mut app).map_err(|e| e.to_string())?;
        if app.dirty && !app.frame_pending {
            app.draw();
        }
    }
    if let Some(t) = app.open.take() {
        // Unmap first so the overlay is gone before the app appears.
        app.shell.wl_surface().attach(None, 0, 0);
        app.shell.commit();
        let _ = conn.flush();
        open_target(&args.opener, &t);
    }
    Ok(())
}

enum Shell {
    Layer(LayerSurface),
    Window(Window),
}
impl Shell {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Shell::Layer(l) => l.wl_surface(),
            Shell::Window(w) => w.wl_surface(),
        }
    }
    fn commit(&self) {
        match self {
            Shell::Layer(l) => l.commit(),
            Shell::Window(w) => w.commit(),
        }
    }
}

/// Watch Hyprland's event socket and report whether the workspace the
/// overlay was opened on is the one showing on its display. Does nothing on
/// other compositors.
fn hypr_watch(tx: calloop::channel::Sender<bool>) {
    use std::io::{BufRead, BufReader};
    let (Some(rt), Some(sig)) = (std::env::var_os("XDG_RUNTIME_DIR"), std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")) else { return };
    // "workspace 4 (4) on monitor eDP-1:"
    let Ok(out) = std::process::Command::new("hyprctl").arg("activeworkspace").output() else { return };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(line) = text.lines().next() else { return };
    let (Some(a), Some(b), Some(m)) = (line.find('('), line.find(')'), line.find("on monitor ")) else { return };
    if b <= a {
        return;
    }
    let my_ws = line[a + 1..b].to_string();
    let my_mon = line[m + 11..].trim().trim_end_matches(':').to_string();
    let path = PathBuf::from(rt).join("hypr").join(sig).join(".socket2.sock");
    let Ok(sock) = std::os::unix::net::UnixStream::connect(path) else { return };
    std::thread::spawn(move || {
        let mut focused = my_mon.clone();
        let mut visible = true;
        for line in BufReader::new(sock).lines().map_while(Result::ok) {
            let showing = if let Some(rest) = line.strip_prefix("focusedmon>>") {
                let (mon, ws) = rest.split_once(',').unwrap_or((rest, ""));
                focused = mon.to_string();
                (focused == my_mon).then(|| ws == my_ws)
            } else if let Some(ws) = line.strip_prefix("workspace>>") {
                (focused == my_mon).then(|| ws == my_ws)
            } else {
                None
            };
            if let Some(v) = showing {
                if v != visible {
                    visible = v;
                    if tx.send(v).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

struct TouchState {
    id: i32,
    start: (f32, f32),
    last: (f32, f32),
    dragging: bool,
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shm: Shm,
    shell: Shell,
    _xdg_shell: Option<XdgShell>,
    pool: SlotPool,
    format: wl_shm::Format,
    scratch: Option<Pixmap>,
    _frac: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    _frac_mgr: Option<WpFractionalScaleManagerV1>,
    _viewporter: Option<WpViewporter>,
    scale: f32,
    frac_seen: bool,
    width: u32,
    height: u32,
    configured: bool,
    ui: Ui,
    renderer: Renderer,
    pointer: Option<ThemedPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    touch: Option<wl_touch::WlTouch>,
    cursor: CursorIcon,
    mods: Modifiers,
    touch_state: Option<TouchState>,
    frame_pending: bool,
    /// Unmapped because its workspace is not showing.
    hidden: bool,
    /// The overlay holds the keyboard while the pointer is on its display.
    kb_exclusive: bool,
    dirty: bool,
    exit: bool,
    open: Option<std::ffi::OsString>,
    qh: QueueHandle<App>,
    conn: Connection,
}

impl App {
    fn request_redraw(&mut self) {
        self.dirty = true;
    }

    fn hold_keyboard(&mut self, hold: bool) {
        if hold == self.kb_exclusive {
            return;
        }
        if let Shell::Layer(l) = &self.shell {
            self.kb_exclusive = hold;
            l.set_keyboard_interactivity(if hold { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::OnDemand });
            if !self.hidden {
                l.commit();
            }
        }
    }

    /// Unmap the overlay while its workspace is away; map it again on return.
    fn set_visible(&mut self, visible: bool) {
        if visible != self.hidden {
            return;
        }
        self.hidden = !visible;
        if visible {
            // A bare commit asks for a fresh configure; drawing resumes there.
            self.dirty = true;
            self.shell.commit();
        } else {
            self.shell.wl_surface().attach(None, 0, 0);
            self.shell.commit();
            self.frame_pending = false;
            self.configured = false;
        }
    }

    fn resized(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let now = Instant::now();
        if !self.configured {
            self.ui.opened_at = now;
        }
        let changed = !self.configured || w != self.width || h != self.height;
        self.width = w;
        self.height = h;
        self.configured = true;
        if changed {
            // The screen's size decides how many folders and items fit.
            self.ui.resize(w as f32, h as f32, now);
        }
        self.dirty = true;
        if !self.frame_pending {
            self.draw();
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Nothing => {}
            Cmd::Redraw => self.request_redraw(),
            Cmd::OpenAndQuit(t) => {
                self.open = Some(t);
                self.exit = true;
            }
            Cmd::Quit => self.exit = true,
        }
    }

    fn update_cursor(&mut self) {
        let want = if self.ui.clickable(&self.ui.hover) { CursorIcon::Pointer } else { CursorIcon::Default };
        if want != self.cursor {
            if let Some(p) = &self.pointer {
                let _ = p.set_cursor(&self.conn, want);
            }
            self.cursor = want;
        }
    }

    fn draw(&mut self) {
        if self.hidden || !self.configured || self.width == 0 || self.height == 0 {
            return;
        }
        let now = Instant::now();
        // While the layout is in motion, draw fewer pixels and let the
        // compositor scale them up: several times the frame rate, and the
        // softness is hidden by the movement. The resting frame is full size.
        let moving = self.viewport.is_some() && self.ui.in_transition(now);
        let s = if moving { (self.scale * 0.62).max(1.0).min(self.scale) } else { self.scale };
        let bw = (self.width as f32 * s).round().max(1.0) as u32;
        let bh = (self.height as f32 * s).round().max(1.0) as u32;
        let stride = bw as i32 * 4;
        let (buffer, canvas) = match self.pool.create_buffer(bw as i32, bh as i32, stride, self.format) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("radial-file: buffer: {e}");
                return;
            }
        };
        if self.format == wl_shm::Format::Abgr8888 {
            // Same byte order as tiny-skia: draw straight into shared memory.
            if let Some(mut pm) = PixmapMut::from_bytes(canvas, bw, bh) {
                self.renderer.draw(&mut self.ui, &mut pm, s, now);
            }
        } else {
            let scratch = match &mut self.scratch {
                Some(p) if p.width() == bw && p.height() == bh => p,
                slot => {
                    *slot = Pixmap::new(bw, bh);
                    match slot {
                        Some(p) => p,
                        None => return,
                    }
                }
            };
            self.renderer.draw(&mut self.ui, &mut scratch.as_mut(), s, now);
            for (d, src) in canvas.chunks_exact_mut(4).zip(scratch.data().chunks_exact(4)) {
                d[0] = src[2];
                d[1] = src[1];
                d[2] = src[0];
                d[3] = src[3];
            }
        }
        let surface = self.shell.wl_surface();
        match &self.viewport {
            Some(vp) => vp.set_destination(self.width as i32, self.height as i32),
            None => surface.set_buffer_scale(s.round().max(1.0) as i32),
        }
        surface.damage_buffer(0, 0, bw as i32, bh as i32);
        surface.frame(&self.qh, surface.clone());
        if buffer.attach_to(surface).is_err() {
            return;
        }
        self.shell.commit();
        self.frame_pending = true;
        self.dirty = self.ui.animating(now);
    }

    fn set_scale(&mut self, s: f32) {
        if (s - self.scale).abs() > 0.001 {
            self.scale = s;
            self.request_redraw();
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, f: i32) {
        if !self.frac_seen {
            self.set_scale(f as f32);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        if self.dirty || self.ui.animating(Instant::now()) {
            self.draw();
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        let (w, h) = cfg.new_size;
        self.resized(w, h);
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, cfg: WindowConfigure, _: u32) {
        // Before the compositor has decided on a size, fall back to something sane.
        let w = cfg.new_size.0.map(|v| v.get()).unwrap_or(if self.configured { self.width } else { 1280 });
        let h = cfg.new_size.1.map(|v| v.get()).unwrap_or(if self.configured { self.height } else { 800 });
        self.resized(w, h);
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            self.pointer = self
                .seat_state
                .get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), surface, ThemeSpec::default())
                .ok();
        }
        if cap == Capability::Touch && self.touch.is_none() {
            self.touch = self.seat_state.get_touch(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.pointer().release();
            }
        }
        if cap == Capability::Touch {
            if let Some(t) = self.touch.take() {
                t.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        let now = Instant::now();
        let m = self.mods;
        let cmd = match ev.keysym {
            Keysym::Escape => self.ui.key_escape(now),
            Keysym::Return | Keysym::KP_Enter => self.ui.key_enter(now),
            Keysym::BackSpace => self.ui.key_backspace(now),
            Keysym::Tab | Keysym::Left | Keysym::Right if self.ui.search_open() && !m.alt => self.ui.key_nav(1, 0),
            Keysym::Up | Keysym::Down if self.ui.search_open() && !m.alt => self.ui.key_nav(0, if ev.keysym == Keysym::Up { -1 } else { 1 }),
            Keysym::Left if m.alt => {
                self.ui.back(now);
                Cmd::Redraw
            }
            Keysym::Up if m.alt => {
                self.ui.up(now);
                Cmd::Redraw
            }
            Keysym::Home if m.alt => {
                self.ui.navigate(places::home(), now, true);
                Cmd::Redraw
            }
            Keysym::h | Keysym::H if m.ctrl => {
                self.ui.toggle_hidden(now);
                Cmd::Redraw
            }
            Keysym::Down | Keysym::Page_Down => {
                if self.ui.scroll(if ev.keysym == Keysym::Down { 42.0 } else { 400.0 }) { Cmd::Redraw } else { Cmd::Nothing }
            }
            Keysym::Up | Keysym::Page_Up => {
                if self.ui.scroll(if ev.keysym == Keysym::Up { -42.0 } else { -400.0 }) { Cmd::Redraw } else { Cmd::Nothing }
            }
            _ => match ev.utf8.as_deref() {
                // Anything printable starts or extends a search (or filters an open list).
                Some(t) if !m.ctrl && !m.alt && !m.logo && !t.is_empty() && !t.chars().any(char::is_control) => self.ui.key_text(t, now),
                _ => Cmd::Nothing,
            },
        };
        self.handle(cmd);
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: u32) {
        self.mods = m;
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        let now = Instant::now();
        for ev in events {
            if &ev.surface != self.shell.wl_surface() {
                continue;
            }
            let (x, y) = (ev.position.0 as f32, ev.position.1 as f32);
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.hold_keyboard(true);
                    if self.ui.motion(x, y) {
                        self.request_redraw();
                    }
                }
                PointerEventKind::Leave { .. } => {
                    // The pointer went to another display: let windows there have the keyboard.
                    self.hold_keyboard(false);
                    if self.ui.leave() {
                        self.request_redraw();
                    }
                }
                PointerEventKind::Press { button, .. } => {
                    let cmd = self.ui.click(x, y, button, now);
                    self.handle(cmd);
                    self.ui.motion(x, y);
                    self.request_redraw();
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let dy = if vertical.absolute != 0.0 { vertical.absolute as f32 * 1.6 } else { vertical.discrete as f32 * 42.0 };
                    if dy != 0.0 && self.ui.scroll(dy) {
                        self.request_redraw();
                    }
                }
                _ => {}
            }
        }
        self.update_cursor();
    }
}

impl TouchHandler for App {
    fn down(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, surface: wl_surface::WlSurface, id: i32, pos: (f64, f64)) {
        if &surface != self.shell.wl_surface() || self.touch_state.is_some() {
            return;
        }
        let p = (pos.0 as f32, pos.1 as f32);
        self.touch_state = Some(TouchState { id, start: p, last: p, dragging: false });
        if self.ui.motion(p.0, p.1) {
            self.request_redraw();
        }
    }
    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, id: i32) {
        let Some(ts) = self.touch_state.take_if(|t| t.id == id) else { return };
        if !ts.dragging {
            // A tap is a click; two quick taps are a double-click.
            let cmd = self.ui.click(ts.start.0, ts.start.1, BTN_LEFT, Instant::now());
            self.handle(cmd);
        }
        self.ui.leave();
        self.request_redraw();
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, id: i32, pos: (f64, f64)) {
        let Some(ts) = self.touch_state.as_mut().filter(|t| t.id == id) else { return };
        let p = (pos.0 as f32, pos.1 as f32);
        if !ts.dragging && ((p.0 - ts.start.0).abs() > 10.0 || (p.1 - ts.start.1).abs() > 10.0) {
            ts.dragging = true;
        }
        let dy = ts.last.1 - p.1;
        ts.last = p;
        if ts.dragging && self.ui.scroll(dy) {
            self.request_redraw();
        }
    }
    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.touch_state = None;
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for App {
    fn event(_: &mut Self, _: &WpFractionalScaleManagerV1, _: <WpFractionalScaleManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            app.frac_seen = true;
            app.set_scale(scale as f32 / 120.0);
        }
    }
}

impl Dispatch<WpViewporter, ()> for App {
    fn event(_: &mut Self, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpViewport, ()> for App {
    fn event(_: &mut Self, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_touch!(App);
delegate_layer!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
