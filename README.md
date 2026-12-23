# Génie

A fast application launcher for Wayland, in Rust. It stays resident, opens in a
few milliseconds, and draws with egui on a layer surface.

Type to search apps, then files, then Ecosia, in that order, with the rest of the files after Ecosia. A calculation, like `2*(3+4)`, shows its result on top, and a URL, like `github.com` or `localhost:3000`, opens in the browser. `folder/name`, `~/path` and `/home/path` list
what's in there, and Tab goes one level down. Everything else is a command:
`/` lists them, and the list narrows as you type.

| Command | What it does |
|---|---|
| `/files name` (`/f`), also `folder/name`, `~/path` and `/home/path` | Files, through [répertoire](https://github.com/Sigma-studios/repertoire) |
| `/zed name` (`/zd`) | Zed's recent workspaces |
| `/spotify` (`/sp`, `/play`), `/spotify name` | Spotify's controls, and search |
| `/queue name` | Search songs, and queue one, or play it if nothing is playing |
| `/pause`, `/next`, `/previous`, `/track-restart` | Control the player |
| `/calc 2*(3+4)` (`/=`), or just `2*(3+4)` | Calculates, and Enter copies the result. Tab puts it in the input to go on |
| `/layout fr` (`/kb`) | Switches the keyboard layout, among those set up in Plasma or COSMIC. `/layout` alone has the next one on top |
| `/kill name` | Your running programs, most memory first. Tab completes, Enter ends one asking first, Alt has forcing it |
| `/list` | Opens a window with every command, by group, and a search bar |
| `/shutdown`, `/restart`, `/logout`, `/lock` | What they say, asking first except to lock: Enter twice. `/power` lists them |
| `/ecosia` (`/ec`), `/maps`, `/youtube` (`/yt`), `/github` (`/gh`), `/amazon`… | Web searches |

Enter or a click runs a result, and an app that's open comes forward rather than starting
again: on KDE, COSMIC, and compositors with wlroots' foreign toplevel management (niri,
Hyprland, sway, labwc). Alt+Enter or Alt+click runs its second action: for an app, its
window moved beside the one in front (started there if it has none). Shift+Alt+Enter or
Shift+Alt+click runs the one called "new-beside": a new window beside the one in front.
Shift+Enter or Shift+click runs the one called "new": New window, on a screen of its own.
Holding Alt shows what Alt+Enter does in the selected row, Shift and Alt what
Shift+Alt+Enter does, and Shift alone, after a moment with nothing typed, what
Shift+Enter does. Alt+Down lists them all. Tab, or Right at the end of the input, completes: `/a` Right gives `/amazon `. Up on the first result walks back through past queries. Five results show, with how many more under them: going down past the fifth shows
twelve, and past those the list scrolls. Escape or
clicking elsewhere hides.

A file's or folder's other actions, in Alt+Down's list: a terminal there (for a file, in
its folder with its path typed in fish, the cursor before it for a command), copying the
file itself, copying its path, and opening it with the other apps that open its type, from
their desktop entries and `mimeapps.list` (the default one is Enter's). A copied file
pastes as a file in a file manager or a chat, an image also as its picture (a JPEG as a PNG
too), a text file as its text in an editor, and anything else as its path in a terminal.
Génie hands it over itself, so a paste works for as long as it's the clipboard's.

Files show their preview as their icon, and the selected one, or the one under the
pointer, shows large in a card beside the list. The previews are
[Fractale](https://github.com/Sigma-studios/fractale)'s, from its `vignette` crate:
images, GIFs (animated), PDFs, SVGs, videos, office documents, fonts, sprites, songs,
and whatever the desktop's thumbnailers know. They're read from and written to the
shared thumbnail cache, `~/.cache/thumbnails`, so what Fractale or Dolphin made shows
at once. Videos, sounds and Orchestre songs play in the card once it has shown them for
half a second, whether the pointer or the keyboard brought them there; moving on or
hiding stops them. Videos need `ffmpeg`, and building needs ALSA's headers
(`libasound2-dev`).

## Running

    genie                    # the daemon
    genie toggle             # what to bind to a shortcut
    genie show [text]        # show, optionally with this query
    genie hide
    genie activate           # run the selected result
    genie quit

The commands start the daemon if it isn't running. `RUST_LOG=genie=debug` shows timings.

## Configuration

`~/.config/genie/config.toml` is optional. Replacing `websearch` or `power` replaces the
whole list; the defaults are in `src/config.rs`. A `power` entry, like a command in
`commands.toml`, can have `aliases`, other names that run it (`/reboot` for `/restart`).

    terminal = ["wezterm", "start", "--"]

    [spotify]
    client_id = "…"

    [[websearch]]
    id = "ddg"
    name = "DuckDuckGo"
    command = "duckduckgo"
    alias = "dd"
    url = "https://duckduckgo.com/?q=%s"
    # In the regular search, instead of Ecosia.
    regular = true

`~/.config/genie/commands.toml`, also optional, adds your own commands. Génie doesn't
bind `shortcut`: it's shown beside the command, for a key you've bound elsewhere. With
`arguments = true`, what's typed after the name goes on the end of `command`:
`/clip 30` below runs `gsr-replay 30`.

    [[command]]
    name = "record-start"
    title = "Recording: start"
    icon = "media-record"
    command = ["gsr-start"]
    shortcut = "Ctrl+Alt+Home"
    aliases = ["rec"]

    [[command]]
    name = "clip"
    title = "Recording: save replay"
    icon = "document-save"
    command = ["gsr-replay"]
    arguments = true

`~/.config/genie/launch.toml`, also optional, says where an app's new window goes, for a
compositor that can be told: each key is a command put before the app's own, inside its
scope. `screen` is for Enter on an app with no window and for Shift+Enter, `beside` for
Shift+Alt+Enter. `bring` is for Alt+Enter: it gets the app's window names,
comma-separated, then `--` and the app's command, and moves its open window beside the
one in front, or starts it there. Without it, Alt+Enter brings the window forward where
it is. `front` is for Enter on an app with a window, given the same: it brings
the window to the screen in front (niri-place swaps the two monitors' screens when it's
on the other one). Without it, Enter brings the window forward where it is. Without the file, or without a key, apps start as they are. Read at every launch.

    screen = ["niri-place", "screen", "--"]
    beside = ["niri-place", "beside", "--"]
    bring = ["niri-place", "bring"]
    front = ["niri-place", "front"]

`/spotify` controls the player as is. Searching and `/queue` need an app from
[Spotify's dashboard](https://developer.spotify.com/dashboard) whose redirect URI is
`http://127.0.0.1:47813/callback`. Adding to the queue also takes Spotify Premium. The first search opens a tab to sign in, with
OAuth and PKCE, so there's no secret to keep. The tokens stay in
`~/.local/share/genie/spotify.json`, readable by you alone.

Usage history lives in `~/.local/share/genie/history.db`. Albert's history is imported,
read-only, the first time that file is created.

## How the window works

KWin (and most compositors) treat `wlr-layer-shell` as the way to have a launcher: no
anchors means centred on the active screen, and the `Overlay` layer stays above
everything. Each show creates a surface and a swapchain, while the GPU device, egui's
textures and the plugins stay alive, which is what makes showing fast. The surface is
larger than the panel, for the shadow and room for the preview card on either side so
the panel stays centred, with an input region so clicks around them pass through. A program started from Génie gets an XDG activation token, requested while
the surface still has focus, and its own systemd scope.

Plugins are compiled in (`src/plugin.rs`). Each query runs on one thread per plugin
and is dropped at the next keystroke.
