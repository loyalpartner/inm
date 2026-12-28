# inm

A native manager for [Incus](https://linuxcontainers.org/incus/) virtual
machines — macOS and Linux — with the SPICE console rendered **inside the
app**, no `remote-viewer` window, no browser.

![demo](docs/demo.gif)

## Why

`incus console --type vga` hands you off to an external SPICE viewer, one
window per machine. With a fleet spread across several Incus projects that
means a lot of window juggling, and every reconnect is a fresh handshake.

`inm` keeps every console you open as a tab. Background tabs stay connected, so
switching back is instant.

## Features

- **Project tree** — every VM across every Incus project, live status, search
  (`⌘F`). The list follows the daemon's own event stream, so a machine
  someone else creates, starts or stops shows up as it happens rather than on
  the next poll.
- **Tab groups** — tabs are grouped by project the way Chrome groups tabs, with
  a stable colour per project and collapsible groups.
- **Embedded console** — the guest screen is decoded by spice-gtk and painted
  directly into the window; mouse and keyboard are forwarded to the guest.
- **Quick open** — `⌘P` to jump to any VM by name or project.
- **Right-click a VM** — open its console, start it, rename it (stopped VMs
  only), or see details: location/cluster member, architecture, profiles,
  CPU/memory limits, live memory usage, and per-interface IPv4 addresses.
- **Remote management** — click the remote name in the sidebar to switch
  servers or open **管理远端…** to add, rename, edit, remove or set the default
  [Incus remote](#managing-remotes).
- **Keyboard first** — `⌘1…9` switch tabs, `⌘W` close, `⌘B` toggle the sidebar.
  Hold `⌘` to reveal the tab numbers.
- **Non-QWERTY hosts** — a Dvorak host keyboard is reverse-mapped to physical
  key positions, so the guest applies its own layout instead of translating
  twice. Detected from the OS (macOS `HIToolbox`, Linux `setxkbmap`/
  `localectl`); override with `INM_LAYOUT=dvorak|qwerty`. The active layout is
  shown in the status bar.
- **Ctrl+Alt+Del** — sendable from the status bar, since a Mac keyboard cannot
  type it.
- **No IME in the way** (macOS) — activating the window selects a plain
  keyboard layout, so console keystrokes reach the guest as literal
  characters instead of a composition candidate window; whatever input source
  you were using is restored when you switch away.

## Managing remotes

![Incus remote management with sample servers](docs/remotes.png)

**切换** switches this window and closes the previous server's console tabs.
**设为默认** changes the default for the Incus CLI and future launches of inm.
To remove a server, first switch away and make sure another server is the default.
The confirmation removes the local remote registration and leaves its VMs intact.

Choose **添加远端** and enter a name, then paste a trust token or an already
trusted HTTPS address with its port. The [add dialog](docs/remote-add.png)
masks tokens. The CLI receives tokens as arguments, so they can briefly be
visible in the local process list. For interactive certificate verification,
run `incus remote add` in a terminal and click **刷新** in the manager.
inm uses the CLI's TLS client credentials and saved server certificates.

Configuration changes run through the installed `incus remote` command.
Both tools use `INCUS_CONF` when set. The default directory is
`~/Library/Application Support/incus` on macOS and
`$XDG_CONFIG_HOME/incus` or `~/.config/incus` on Linux.

## How it works

```
Incus daemon REST API  ──►  data + control websockets  ──►  libspice-client-glib  ──►  gpui
  (local socket or TLS)         (SPICE byte stream)             (decode)              (paint)
```

- `inm` talks directly to the daemon for VM operations and consoles. A
  `POST .../console?type=vga` (the same call `incus console --type vga` makes
  internally) hands back a data and a control websocket secret; `inm` connects
  those itself and proxies the data channel onto a throwaway local Unix
  socket, since spice-client-glib only knows how to dial a filesystem path.
  SPICE opens one connection per channel (main/display/inputs/...), not one
  for the whole session, so this proxy keeps accepting and hands each new
  connection its own fresh websocket.
- Each operation holds its own connection settings from start to finish.
  Switching servers leaves all follow-up requests and SPICE channels bound
  to the original server. The UI discards results from earlier connections.
- The instance list is driven by `GET /1.0/events?type=lifecycle`, the same
  stream `incus monitor` reads — `all-projects=true`, since that endpoint is
  otherwise scoped to a single project while the sidebar shows them all. A
  slow poll runs underneath it: a websocket can stop delivering without ever
  erroring, so the stream pings to detect a half-open socket, re-reads the
  full list on every reconnect, and the poll bounds how long a stream that
  fails outright can leave the list stale.
- Protocol and image decoding are spice-gtk's — the same library
  `remote-viewer` uses.
- All SPICE sessions share **one** GLib thread and one main loop. A
  `GMainContext` can only be owned by one thread, so a thread per session
  deadlocks.
- The UI is [gpui](https://www.gpui.rs/), Zed's GPU-accelerated framework.
  Frames are capped at 60fps by default (each one is a fresh GPU texture
  upload, not free) — lower it with `INM_FPS` on hardware that can't keep up.
  Hidden tabs skip conversion entirely.

## Requirements

Install the Incus CLI to manage remote registrations. You can add a server
from the sidebar or reuse an existing configuration.

**macOS** (managing a remote Incus host — macOS has no local Incus daemon):

- Homebrew, `brew install incus spice-gtk`

**Linux**:

- `incus` and `spice-gtk` (Arch: `pacman -S incus spice-gtk`)
- Arch: [`inm`](https://aur.archlinux.org/packages/inm) on the AUR

## Build

**macOS**:

```sh
PKG_CONFIG_PATH=/opt/homebrew/opt/spice-gtk/lib/pkgconfig cargo build --release
```

**Linux** (`spice-gtk`'s own `pkg-config` file is on the default search path):

```sh
cargo build --release
```

## Status

A personal tool, built for a specific fleet.

## License

MIT
