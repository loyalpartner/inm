# inm

A native macOS and Linux workspace for [Incus](https://linuxcontainers.org/incus/)
virtual machines, Windows Remote Desktop and VNC. SPICE, RDP and VNC sessions open
in tabs inside the app.

![demo](docs/demo.gif)

## Why

`incus console --type vga` hands you off to an external SPICE viewer, one
window per machine. With a fleet spread across several Incus projects that
means a lot of window juggling, and every reconnect is a fresh handshake.

`inm` keeps every console you open as a tab. Background tabs stay connected, so
switching back is instant.

## Features

- **Connection sidebar** — **全部** lists Incus VMs and saved RDP and VNC
  desktops together, one row per connection. Filter with **Incus**, **RDP**
  or **VNC**. Switching filters keeps the search and active session. Press
  `⌘F` to search the current list or `⌘P` to search across all sources.
  Hover for details and actions, or right-click for the full menu. Use **＋**
  to add a connection or an Incus remote.
- **Pinyin search** — type `beijing`, `bj`, or `bjwin11` to find `北京-Win11`
  in either search box. Both also search saved groups, RDP usernames, Incus
  remotes, projects and cluster members. Matching is local and case-insensitive.
  Quick open gives a literal title priority over a pinyin match.
- **Favorites and usage** — click **☆** to pin a connection. Within pinned
  and unpinned rows, frequently used machines come first. Each successful
  session counts once when its first frame arrives. The weight of a visit
  halves every 14 days. Recent use breaks ties, followed by name.
  Failed attempts, automatic reconnects and temporary desktops do not count.
  Switch filters or click **刷新** to apply new scores. **设置 → 清空使用记录**
  resets the current filter's history after confirmation. **全部** clears all
  three sources. Pins, profiles and open sessions stay in place.
- **Session tabs** — drag a tab to move that session anywhere in the strip.
  Reconnecting keeps the tab in its current position. Duplicate names get
  a short qualifier in the sidebar and tab strip.
- **Split view** — open two tabs, then press `⌘D` or click **分屏**. Both
  desktops stay live. The first click on the other side switches focus.
  Keyboard input, clipboard actions and screenshots follow the focused pane.
  Press `⌘D` again to keep that pane in view.
- **Workspace restore** — on normal exit, inm remembers the order of saved
  desktops and Incus consoles, the selected tab, split view and sidebar visibility.
  Click **连接** to sign in again. Temporary RDP and VNC sessions are skipped.
- **Embedded console** — the guest screen is decoded by spice-gtk and painted
  directly into the window; mouse and keyboard are forwarded to the guest.
- **Incus audio** — SPICE consoles start muted. Click **开启声音** in the
  status bar or fullscreen toolbar to play on the local output device.
  **无音频通道** means the console has no SPICE playback channel. Check the
  VM's virtual sound card and SPICE audio configuration. If the channel
  is present but idle, check the guest's selected output and volume.
- **Session mute** — click **静音** or **开启声音** to control the current
  SPICE or audio-enabled RDP session. Other tabs keep their own settings
  and can play in the background. Neither protocol requests a microphone.
- **All servers** — inm lists VMs across all Incus remotes and projects
  by default. The current server has live events. The others refresh every
  minute or on `⌘R`. Search by VM, project, cluster member or remote name.
- **Quick open** — `⌘P` prioritizes available connections, exact names, pins
  and usage, even when the sidebar is filtered.
- **RDP from Incus** — right-click a running VM and select **通过 RDP 连接…**.
  inm fills in a single usable address or lets you choose a NIC. If the agent
  reports no usable address, enter a hostname or IP manually. Your computer
  must be able to reach the guest directly. The VM must accept RDP connections.
  Changing the selected address clears the entered password.
- **Session diagnostics** — click **诊断** or press `⌘I` to see frame rate,
  resolution, sound and recent connection events. RDP network readings depend
  on the server. A dash indicates missing data. The last 64 events are kept
  in memory per window. They contain session numbers, protocol and status only.
- **Custom shortcuts** — press `⌘,` or select **快捷键** in diagnostics. Click a
  binding, press a combination, then choose **保存快捷键**. Press Escape to
  cancel capture. Use **恢复默认** and save to restore the defaults. The 11
  configurable commands require Command (Super on Linux) and a letter. Tab
  numbers and clipboard commands remain reserved. Overrides are stored in
  `shortcuts.json` beside `rdp.json`. The shortcuts below are the defaults.
- **Fullscreen** — click **全屏** or press `⌃⌘F` in a console. Move the
  pointer to the top center or press `⌘B` to show the floating toolbar.
  Switch sessions, take screenshots, send Ctrl+Alt+Del, or exit fullscreen
  from the toolbar. `⌘F` opens quick search in fullscreen. Escape closes an
  open menu and otherwise reaches the guest during an active session.
- **Screenshots** — click **截图复制** or press `⌘⇧S` to put the current SPICE,
  RDP or VNC frame on the local clipboard as a full-resolution PNG. To save a
  file, choose **另存为…** or press `⌘⌥⇧S`. Neither action includes window
  controls, other tabs or local dialogs. Linux image copy requires `wl-copy`
  (Wayland) or `xclip` (X11).
- **Right-click a VM** — open its console, start it, rename it (stopped VMs
  only), or see details: location/cluster member, architecture, profiles,
  CPU/memory limits, live memory usage, and per-interface IPv4 addresses.
- **Remote management** — open **设置 → 管理 Incus 远端…** to switch,
  add, rename, edit, remove or set the default [Incus remote](#managing-remotes).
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

## One desktop with multiple addresses

For RDP or VNC, enter up to eight addresses for **the same computer** in
**地址**, separated by commas. For example, enter `office-pc, 192.168.1.20, [fd00::20]:3390`.
Each address may have its own port. The defaults are 3389 for RDP and 5900
for VNC. In an Incus guest's connection dialog, **全部地址 · 自动选择** fills
in the addresses reported by the guest.

On a new connection, inm tries the configured TCP endpoints concurrently and
chooses the first one that connects within five seconds. This measures
connection setup time. **连接诊断** shows the selected IP. VNC keeps that
socket. IronRDP opens a fresh socket to the selected IP and checks the
certificate against the selected host. A failed login ends that attempt.
inm never cycles through passwords or tries a second login on another address.
Changing the list clears the password and requires you to reconfirm any
Keychain credentials. Existing single-address connections keep their usual
timeouts.

## Share connections on the LAN

1. Open **设置 → 局域网同步** on both computers. Choose **分享本机配置**
   on the source and **查找设备** on the receiver. Both devices need a
   private IPv4 address on the same subnet and local network access.
2. Select the temporary name shown by the source. Check that both computers
   show the same pairing code. Close the panel immediately if they differ.
   Confirm on both sides to send the connection list over TLS 1.3.
3. Check the incoming addresses and accounts. Press **一键同步** to add the
   missing entries. Existing connections stay in place. A matching name in
   the same group, an overlapping VNC address, or an overlapping RDP address
   with the same account counts as a conflict within its protocol.
4. Open **设置 → 管理 Incus 远端** to authorize any new HTTPS remotes.
   The pending list lives in `incus-pending.json`. Use a fresh trust token
   if the Incus CLI needs one. Registered servers and their instances continue
   to come from the local Incus configuration.

Sharing is manual and one-way. The mDNS service `_inm-sync._tcp.local.`
uses a temporary name. Closing the panel stops discovery or sharing. Each
transfer is limited to one peer, two minutes, 512 entries and 1 MiB. Only
saved RDP and VNC profiles and registered Incus HTTPS endpoints are shared.
This includes RDP usernames, audio and display preferences, groups and names.
Passwords, Keychain IDs, trust tokens, client keys, certificates, history and
open sessions stay local. In case of an interrupted write, run the import
again to pick up any remaining entries.

## VNC

Choose **＋ → 新建 VNC 连接…** or press `⌘N` in the **VNC** tab. Enter a hostname or IP
address, optionally followed by a TCP port, for example `host:5901` or
`[::1]:5901`. The default port is 5900. You can also right-click a running
Incus VM and choose **通过 VNC 连接…** to prefill its address. The guest
must run a VNC server reachable from your computer.

- **连接** opens a tab. **保存并连接** also saves the address, optional name,
  group and profile ID in `vnc.json` beside `rdp.json`. Passwords are never
  saved. Click **编辑** to change or remove a profile. Existing sessions
  keep their original target until you reconnect.
- Enter a classic VNC password of up to 8 bytes, or leave it empty to request
  unauthenticated access. With a password, inm requires VNC authentication.
  **The session is unencrypted.** Use a trusted network or an SSH tunnel.
  See [RFC 6143, section 7.2.2](https://www.rfc-editor.org/rfc/rfc6143.html#section-7.2.2).
- For [Mac Screen Sharing](https://support.apple.com/guide/mac-help/mh11848/mac),
  enable **VNC viewers may control screen with password** on the remote Mac.
  Use the dedicated VNC password. macOS account authentication is unsupported.
  inm negotiates RFB 3.8 when the Mac advertises 3.889.
- For two displays, **主屏** opens by default. Choose **副屏** to switch,
  **分窗** to open the second display in its own window, or **总览** to see
  the whole desktop. inm uses the server's
  [ExtendedDesktopSize](https://github.com/rfbproto/rfbproto/blob/master/rfbproto.rst#extendeddesktopsize-pseudo-encoding)
  layout when available. On Macs that send a single image, inm can infer
  unequal displays from a step in the black margins and treats the larger
  display as primary. Ambiguous layouts stay in overview.
- The embedded client supports RFB 3.3, 3.7 and 3.8 with Raw, CopyRect and
  server-initiated desktop resizing. Keyboard, pointer, scrolling, split view,
  fullscreen and screenshots work in the tab. TLS/VeNCrypt, audio and
  clipboard synchronization are unsupported.

## Windows Remote Desktop

Choose **＋ → 新建 RDP 连接…** or press `⌘N` outside the **VNC** tab. Enter the machine name or
IP address, Windows account and password. A port is optional (default 3389).
Examples include `desktop.example.test`, `192.0.2.10:3390` and `[2001:db8::1]:3389`.
Accounts can include a domain, e.g. `DEV\alice`. The client connects directly
to the Windows host over the network. No Incus server or CLI is needed for RDP.

- **连接** opens a temporary connection. **保存** stores the address, account,
  optional label and group. **保存并连接** does both.
- On macOS, check **保存配置时将密码存入 macOS 钥匙串** and save to remember
  the password. Leave the password field empty next time to use the saved
  credential. Uncheck the option and save to forget it. A different host,
  port or account requires a new password. The JSON file contains only a
  reference to the credential. Temporary connections never store passwords.
- Right-click a saved profile or click **•••**, then choose **编辑连接…**. Changes take effect on the next connection.
  Removing a profile leaves its open tab intact.
- **声音 → 在本机播放** requests Windows audio on your local output device.
  Playback defaults to **静音**. The client does not request microphone input.
  A connected tab can keep playing in the background. Reconnect after changing
  the setting. The status bar tracks the static RDPSND channel for each tab.
  **等待音频协商** means Windows has not offered formats. **等待音频数据**
  means a format was selected and no packets arrived recently. **正在接收音频**
  indicates incoming data. **收到静音数据** indicates all-zero 16-bit PCM.
  **远端音量为零** indicates that the session sent zero volume for both channels.
  Check that Windows has selected **Remote Audio** in its output settings.
- **显示器 → 双屏** requests two horizontal 1920 × 1080 Windows displays.
  If Windows confirms the layout, use **总览**, **主屏**, **副屏** or **分窗**
  in the status bar or fullscreen toolbar. The separate window opens on a
  second local display when available. Closing it or switching tabs returns
  to the overview. Screenshots include both displays. If Windows changes or
  declines the layout, inm shows the full desktop. The dual display request
  disables dynamic sizing for that connection.
- Use **保存并连接** to keep these choices. Older inm versions may refuse
  to load profiles with either option enabled. Disable both and save before
  switching back to an older build.
- By default, the RDP desktop follows the visible console pane in logical pixels after
  300 ms of idle time. On a server without working Display Control, IronRDP
  can reconnect once at the new size. Further changes scale the image locally.
- On RDP servers with dynamic resizing, click the resolution in the fullscreen
  toolbar to request 720p, 1080p, 1440p, or **跟随窗口**. Each tab remembers
  fixed size until you exit fullscreen. The toolbar shows the received frame size.
- On a high-DPI screen, enable **高清** in the status bar, or choose
  **跟随窗口 · 高清** in fullscreen. This tab will request up to 2× resolution
  and matching Windows scaling, with a maximum dimension of 4096 pixels.
  Windows controls whether the requested scaling takes effect.
- With the Windows desktop focused, use `⌘Enter` for the Windows key.
  `⌘A`, `⌘X`, `⌘S`, `⌘Z` and `⌘Y` send the corresponding Ctrl shortcuts.
  Horizontal scrolling and drag release positions are forwarded to RDP.
- In the focused RDP desktop, press `⌘C` or `Ctrl+C` to copy text, images
  or files to your computer. Press `⌘V` to paste into Windows. Physical
  `Ctrl+C` still reaches Windows terminals. Menu copies stay remote.
- Clipboard redirection must be enabled on the server. Text is limited to
  1 MiB. Images use PNG or Windows bitmaps with a 32 MiB transfer limit.
  Use **截图复制** to paste a screenshot into another Windows session.
- For files, copy in Finder, focus the destination folder in Windows Explorer,
  press `⌘V`, then confirm the destination and selection. Keep the session
  focused until the transfer finishes. For longer transfers, the bottom-right
  panel shows byte progress and a **取消传输** button. Sending progress counts
  unique bytes served to Windows. Check the destination folder for the final
  result, especially after cancellation. Copy up to 32 regular files totaling
  64 MiB per operation. Folders and symbolic links are unsupported.
- When copying from Explorer, wait for the notice before pasting in Finder.
  The app keeps the last downloaded batch in a temporary directory until
  another batch replaces it or the window closes. File transfer requires
  server support for clipboard file streaming. Linux uses `wl-clipboard`
  on Wayland or `xclip` on X11 for file URLs.
- IronRDP requires NLA. If the certificate
  cannot be verified, check its SHA-256 fingerprint with the administrator
  before granting trust for that connection only. Escape rejects the prompt.
- The RDP status bar and wide fullscreen toolbar show the number of frames
  delivered to the UI per second. An idle desktop can show 0 fps. Average RTT
  and estimated bandwidth appear only when the server reports them. Readings
  expire after 15 seconds. A gray dot indicates that RTT is unavailable.
- If an established desktop loses transport and the server issued a resume
  cookie, IronRDP can make one automatic attempt, with a 60-second cooldown
  between attempts. After delays of 2, 4 and 8 seconds, the client checks TCP
  reachability until the original endpoint responds. Only then does it try
  to resume. Choose **取消重连** to stop and keep the tab. After sleep, the
  client releases held inputs and syncs known keyboard indicators.
  Reconnection validates TLS again. A trust exception is scoped to the same
  open session, endpoint, certificate and validation error. It never reads
  credentials again from Keychain.
- To retry a disconnected session, choose **重新连接** in its tab or select
  the saved profile. Cancelling keeps the tab and the last error. A new attempt
  reuses the tab position.
- Closing a tab disconnects the client. It does not request Windows logoff.
  Drive mapping and gateway connections are outside its scope.

Profiles live in `$XDG_CONFIG_HOME/inm/rdp.json` when that variable is an
absolute path. Otherwise the defaults are `~/Library/Application Support/inm/rdp.json`
on macOS and `~/.config/inm/rdp.json` on Linux. The adjacent
`navigation.json` stores favorites, the last ten distinct connections and
dated usage scores for up to 256 targets. Keys are RDP or VNC profile IDs or Incus
remote, project and VM names with a digest of the remote address. Until the
first change, the sidebar reads the legacy `rdp-activity.json` if present.
The old file is left intact. Subsequent edits in older versions are separate.
`workspace.json` in the same directory stores the layout, saved RDP and VNC profile IDs
and Incus remote, project and VM names with a digest of the remote address.
It contains no passwords, screen contents or clipboard data.

## Managing remotes

![Incus remote management with sample servers](docs/remotes.png)

**切换** selects the Incus server that supplies live events. All configured
servers remain in the list and existing tabs stay connected.
**设为默认** changes the default for the Incus CLI and future launches of inm.
To remove a server, first switch away and make sure another server is the default.
The confirmation removes the local remote registration and leaves its VMs intact.

Choose **＋ → 添加 Incus 远端…** and enter a name, then paste a trust token or an already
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

The app still links against spice-gtk even when used only for RDP or VNC.
Install the Incus CLI to manage remote registrations. You can add a server
from the sidebar or reuse an existing configuration.

**macOS** (managing a remote Incus host — macOS has no local Incus daemon):

- Homebrew, `brew install incus spice-gtk cmake`

**Linux**:

- On Arch Linux (x86_64), run `yay -S inm` to build and install [`inm` from the AUR](https://aur.archlinux.org/packages/inm). Launch it with `inm`. For screenshot and RDP file clipboard support, install `wl-clipboard` on Wayland or `xclip` on X11.
- For a manual build, install spice-gtk, CMake and ALSA development files (Arch: `pacman -S spice-gtk cmake alsa-lib`, Debian/Ubuntu: `libasound2-dev` for ALSA).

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
