# radial-file

![Folders as bubbles over the desktop](docs/home.png)

Your folders as bubbles, floating over whatever you were doing. Click a bubble to go in,
start typing to find something, double-click a file and it opens and gets out of the way.

Big bubbles are the folders inside the one you're in, smaller ones are the folders inside those, and files sit in
little cards. It opens on the display you are on and leaves your bar alone.

Linux with Wayland only, and I've only tried it on Hyprland. There it also hides when you switch
workspace and comes back when you do. On desktops that can't do overlays, such as GNOME, it should
open as a full-screen window instead (`--window` does the same). If you make it better, even better.

It's written in Rust and draws everything itself: no GPU and no toolkit.

## Using it

| Do this | To |
| --- | --- |
| click a folder bubble | go into it |
| Back in the bottom bar | previous folder, or up one level when there is no history |
| click a file | pop out a preview |
| double-click a file | open it and close the overlay |
| click "N more" on a card | list every file, with size and date |
| click a "+N" bubble | list the folders that did not fit |
| right-click a folder or a file | open the folder in your file manager |
| Esc | close a popup, else go back; close when you are where you started |
| click empty space, or the X in the bar | close |
| Backspace / Alt+Left, Alt+Up, Alt+Home | back, up, home |
| Ctrl+H | show hidden files |
| just start typing | search (below), or filter an open file list |
| Root in the bottom bar or the path at the top | the whole computer: `/tmp`, `/mnt`, other drives |
| type a path (`/tmp`, `~/projects`) then Enter | go straight there |

The dock has back, home, your pinned folders (GTK bookmarks, the Nautilus
sidebar), mounted drives, the hidden-files toggle, "open this folder in the
file manager", and close. Running the command again while it is open closes it,
so one key can toggle it.

## How it decides what to show

The folder you are in is named at the top, not drawn. Each of its subfolders
is a large, bright, glowing bubble with a folder mark, all the same size, on a
grid of straight rows and columns in alphabetical order. Each level below is
smaller, darker and quieter.

- A main folder with files gets a card beside it: all of them if there are six
  or fewer, otherwise the newest three and an "N more" link.
- Its subfolders, and theirs, branch out beside it as bubbles only. Deeper
  levels never list files.
- Files that are in no subfolder (loose in the folder you are looking at) are
  always in a wide box at the bottom centre, just above the dock. Its title row
  also shows the details of whatever is under the pointer.

In a folder with more than 5,000 things in it, only the first 5,000 are read.

Folders are opened most promising first: recently changed ones, the well-known
home folders, never build junk such as `node_modules` or `target`. Everything
belonging to a main folder stays inside its own patch of the screen and
nothing overlaps. See `src/layout.rs`.

Behind everything drawn there is a soft dark halo that tapers away to nothing,
so names stay readable over whatever is on screen. `--halo 0.95` makes it
darker, `--halo 0` turns it off. The whole screen behind (everything but the
bar, which stays clickable) is also dimmed; `--dim 0.85` is darker, `--dim 0`
leaves it clear. The dimming fades in as the bubbles grow.
When a folder opens, its main folders grow from a point, their branches sprout
from them, and the halo spreads out last (about half a second in all; you can
click before it finishes).

Back is in the bar at the bottom. With no history it goes up to the parent
folder.

## Search

Type anywhere and a search bar replaces the folder name. It searches the names
of everything under the folder you are in (build junk and hidden files
excluded), from an index built in the background while you type.

- Main folders that hold a match light up with a count; the rest dim. A path
  runs from the search bar to each lit folder and a pulse travels down it with
  every keystroke.
- Each lit folder shows its best few matches branching out beside it. Click
  one: a folder takes you there, a file previews (double-click opens).
- Click a lit folder to search inside it with the same words.
- Enter opens two boxes, Folders and Files, with up to 300 matches in each. Arrow keys
  choose, Tab switches box, Enter opens. If there is only one match, the first
  Enter opens it, once the search has finished.
- Esc closes the boxes, then clears the search.

From Root it searches the whole computer (skipping `/proc`, `/sys`, `/dev`,
`/run`), up to 400,000 entries, nearest folders first.

A file list ("N more") has its own filter box: typing narrows that list, and
Enter opens the file when one is left.

## Folders with too many subfolders

The grid shrinks its bubbles to fit more (down to about 70%). Past that, the
last spot becomes a "+N" bubble that opens a list of the rest. Matches inside
those still count on the "+N" bubble when searching.

## Colours

The panel colour follows the desktop theme, and the accent is the opposite hue
of the theme's accent, so the explorer goes with the desktop but is easy to
tell apart from it (orange theme, blue explorer). The theme is Omarchy's
current one (`colors.toml`) if there is one, otherwise Hyprland's active border
colour, otherwise a default pink. Colours are then adjusted for contrast:
panels are kept near-black, a dim accent is lifted, and text on the accent
flips between dark and white. `--accent '#rrggbb'` sets the accent exactly.

PDFs show their first page if poppler's `pdftoppm` is installed (it is not
required). Other thumbnails come from the shared thumbnail cache (`~/.cache/thumbnails`, so
whatever your file manager has already thumbnailed, videos and PDFs included),
then from decoding images directly. Nothing is written to disk.

## Build and run

    cargo build --release
    ./target/release/radial-file            # home folder
    ./target/release/radial-file ~/projects # somewhere else
    ./target/release/radial-file --help

You need Rust, `pkg-config`, libxkbcommon and a Wayland desktop. The first build downloads the
Rust libraries it uses. Nothing gets installed; to remove it, delete the folder. To open it with a key in Hyprland's
Lua config:

    hl.bind("SUPER + E", hl.dsp.exec_cmd("/path/to/radial-file/target/release/radial-file"))

In the older `hyprland.conf` format:

    bind = SUPER, E, exec, /path/to/radial-file/target/release/radial-file

## Testing without a compositor

`--render` keeps it off the screen and draws to a PNG instead. Clicks, typing and keys
can be simulated too, and then it also stays off the screen:

    radial-file --render out.png --size 1600x1000 --scale 1.6 --print
    radial-file --render out.png --click 380,878        # open a file list
    radial-file --render out.png --click 344,504 --at 170  # mid-animation
    radial-file --rclick 344,504                        # prints what right-click opens

![Searching](docs/search.png)

`cargo test` checks listing, search, clicks, names and colours on small made-up folders.
The pictures here are drawn this way too, from made-up folders.

## Source map

- `scan.rs` directory listings, cached, scanned in parallel
- `layout.rs` what to show and where
- `ui.rs` navigation, hit testing, popups, animation timing
- `render.rs` drawing
- `thumbs.rs` thumbnails on worker threads
- `search.rs` background index and name matching
- `text.rs` fonts and labels
- `theme.rs` colours from the desktop theme
- `mist.rs` the soft dark halo behind everything
- `places.rs` pinned folders and drives
- `main.rs` Wayland and the command line
- `tests.rs` the tests

## License

MIT, so go for it. The libraries it is built with have their own open licenses (MIT, Apache-2.0,
BSD, Zlib and similar); `Cargo.lock` lists them.
