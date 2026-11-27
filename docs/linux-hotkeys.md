# Linux hotkeys (external, passive)

On Linux/Wayland the app does **not** install compositor hooks and does not send
synthetic input to the game. Actions are available through the app-owned
GlobalShortcuts portal, an optional read-only evdev fallback, and a small CLI
client. All paths invoke the same registered hotkey callback.

```text
GenshinHelper ctl <action>
```

The client posts `{"action": "<action>"}` to the app's existing loopback HTTP
server (`http://127.0.0.1:8765/hotkey_action` by default) and exits non-zero if
the app is not reachable or the action is unavailable.

- The server only accepts `POST` from a loopback peer **without** an `Origin`
  header, so a web page cannot trigger actions through the local server.
- The app must be running. The engine must not be in `--standby` (standby
  disables action delivery, exactly like the native hotkey path).
- The port comes from `config.json` (`ws_port`, default `8765`). If the app was
  started with a custom port, pass the same port **before** the subcommand:

```bash
GenshinHelper --port 9000 ctl sync
GenshinHelper --config /path/to/config.json ctl sync
```

- `GenshinHelper ctl --list` prints the canonical action names.
- `GenshinHelper ctl` with no action also prints the list.

## App-owned shortcuts (GlobalShortcuts portal)

At startup the app tries `org.freedesktop.portal.GlobalShortcuts` through
`ashpd` and registers all 11 actions with their in-app defaults as
`preferred_trigger`. Portal activations call the same
`HotkeyBackend::trigger()` callbacks as the CLI path, so both routes execute
identical action code.

- App ID: `io.github.tuanminh26596.GenshinHelper`
- Override: `GH_PORTAL_APP_ID`

The portal requires the app ID to match a `.desktop` basename and `Exec` to
resolve to the real binary. The app handles that automatically: if
`$XDG_DATA_HOME/applications/<app-id>.desktop` is missing, it writes a managed
entry with the current executable's absolute path; if the entry carries
`X-GenshinHelper-Managed=true` and the binary moved, it updates it. Existing
user/package desktop entries are never overwritten.

A template is also provided at
`linux/io.github.tuanminh26596.GenshinHelper.desktop` for packaging or manual
installs:

```bash
mkdir -p ~/.local/share/applications
cp linux/io.github.tuanminh26596.GenshinHelper.desktop ~/.local/share/applications/
# Edit Exec= to the absolute path if GenshinHelper is not in PATH.
```

If the portal still says `App info not found`, the desktop file is missing, its
basename does not match the app ID, or `Exec` does not resolve. Restart
`xdg-desktop-portal` (or log out/in) if a running portal keeps reporting it
missing.

If the portal, host-app registration, session, or bind request fails, the app
logs one warning and keeps the CLI path below. It does not retry or loop.

### Which path works where

| Compositor / desktop | Portal behavior | What to do |
| --- | --- | --- |
| KDE Plasma | `xdg-desktop-portal-kde` implements GlobalShortcuts and offers the preferred defaults. | Confirm/adjust in **System Settings → Shortcuts**; no config file needed. |
| Hyprland (XDPH) | Registers actions but ignores `preferred_trigger` and does not bind keys itself. | Add `global` binds, or enable the opt-in evdev fallback below for app-owned keys. |
| niri | No GlobalShortcuts backend in the common portal stack. | Enable the opt-in evdev fallback below, or use CLI binds. |
| sway / wlroots | Usually no GlobalShortcuts backend (XDPH only if installed/selected). | Enable the opt-in evdev fallback below, or use CLI binds. |
| GNOME | Depends on the installed `xdg-desktop-portal` backend; if GlobalShortcuts is absent the app falls back. | Use the desktop shortcut UI if present, otherwise evdev/CLI. |

For Hyprland the bind target is `<app-id>:<action>`, for example
`io.github.tuanminh26596.GenshinHelper:sync`. The app logs the app ID and all
action IDs at startup.

Hyprland 0.56+ Lua config:

```lua
hl.bind("ALT + F11", hl.dsp.global("io.github.tuanminh26596.GenshinHelper:sync", true))
```

Classic Hyprland config:

```conf
bind = ALT, F11, global, io.github.tuanminh26596.GenshinHelper:sync
```

Use a press bind (not a release bind) so the portal receives `Activated`; the
explicit `true` in the Lua example forces an activate event. Repeat for every
action ID logged by the app or listed by `hyprctl globalshortcuts`.

To test one action without editing the config:

```bash
hyprctl eval 'hl.dispatch(hl.dsp.global("io.github.tuanminh26596.GenshinHelper:radar_toggle", true))'
```

## Actions

| Action | Default in-app key | Effect |
| --- | --- | --- |
| `sync` | `Alt + F11` | Sync the current position and mark it on the HoYoLAB map. |
| `debug` | `Alt + F12` | Capture a diagnostics bundle. |
| `switch` | `Alt + Q` | Switch focus between the game and the map tab. |
| `nav_mark` | `Alt + F` | Mark a navigation point. |
| `nav_undo` | `Alt + T` | Undo the last navigation mark. |
| `nav_guide` | `Alt + H` | Toggle the route guide card. |
| `nav_next` | `Alt + E` | Advance to the next route step. |
| `nav_layout` | `Alt + F7` | Toggle HUD layout edit mode. |
| `nav_toggle` | `Alt + X` | Toggle the Mini-HUD. |
| `nav_unlock` | `Alt + F6` | Cancel the current target lock. |
| `radar_toggle` | ``Alt + ` `` | Toggle the Live Radar. |

These defaults are used as the portal's `preferred_trigger` where the desktop
supports it. On compositors that do not manage portal binds, the CLI binds below
are the fallback. The labels are also used inside the app's HUD text.

## Layer-shell overlay

The HUD/toast overlay uses `wlr-layer-shell` on `Layer::Overlay` with namespace
`genshin-helper`. It is a separate passive surface:

- empty input region outside edit mode → clicks pass through;
- keyboard interactivity is always `None` → it never takes keyboard focus;
- edit mode (radar/nav only) temporarily accepts pointer events for drag/resize.

Placement is relative to the game window's monitor from the Linux
`WindowQuery` geometry, with the game window's origin as zero offset
(fullscreen). `GH_OVERLAY_OUTPUT=<output-name>` overrides the target output.

### Window geometry on Hyprland

When `HYPRLAND_INSTANCE_SIGNATURE` is set, a passive background poller reads
only `hyprctl -j clients` and `hyprctl -j monitors`. It never sends dispatch,
keyword, focus, or input commands. Polling is about once per second and is
forced immediately on window attach/loss. The query returns:

- the game window position/size (logical compositor coordinates),
- its monitor position/size, with the monitor scale applied.

Moving or resizing the game window updates the overlay origin on the next
low-rate refresh (and the overlay repositions its latest frame). Fullscreen
windows use the monitor rectangle directly, i.e. zero offset.

On niri, sway, or other compositors without this Hyprland query, the app falls
back to the capture stream/output-origin model. Use
`GH_OVERLAY_OUTPUT=<output-name>` when the game is not on the first output.

Game windows are matched by `Genshin Impact`/`原神` in the title or class, or by
the Wine/Proton classes `genshinimpact.exe`, `steam_app_*`, and `steam_proton`.

If the Hyprland window size and the PipeWire WINDOW stream size disagree, the
app logs one rate-limited warning naming both sizes. That usually means the
portal captured the wrong window. Tracking continues unchanged; restart capture
or re-select the game window if the sizes are wrong.

### ScreenCast restore token

The portal restore token is stored at:

```text
${XDG_DATA_HOME:-$HOME/.local/share}/genshin-helper/cache/portal_screencast_token
```

`GH_PORTAL_TOKEN_FILE=<path>` overrides that location. To forget the saved
capture choice and force a new portal picker next start:

```bash
GenshinHelper --reset-capture
```

The flag deletes the token file (if present), prints its path, and exits.

The toast debug action is:

```bash
GenshinHelper ctl toast
```

It uses a native-loopback, `POST`-only `/debug_toast` endpoint that rejects any
`Origin` header and is intentionally not part of `HOTKEY_ACTIONS`.

If the ScreenCast source is a **monitor**, the overlay can appear in the
captured frame and contaminate CV; the app logs one startup warning. Prefer a
WINDOW source. On Hyprland you can also add the optional `no_screen_share` rule
below.

### Hyprland layer rules (Hyprland 0.56+ Lua config)

```lua
hl.layer_rule({
  match = { namespace = "genshin-helper" },
  no_anim = true,
  blur = false,
})
```

Optional, to keep the overlay out of screen sharing/capture:

```lua
hl.layer_rule({
  match = { namespace = "genshin-helper" },
  no_screen_share = true,
})
```

Classic 0.53+ hyprlang syntax:

```conf
layerrule = no_anim on, match:namespace genshin-helper
layerrule = blur off, match:namespace genshin-helper
```

## Hyprland

Add to `~/.config/hypr/hyprland.conf` (use `bind`, not `bindr`/`bindl`, and an
absolute binary path if `GenshinHelper` is not in `PATH`):

```conf
bind = ALT, F11, exec, GenshinHelper ctl sync
bind = ALT, F12, exec, GenshinHelper ctl debug
bind = ALT, Q,   exec, GenshinHelper ctl switch
bind = ALT, F,   exec, GenshinHelper ctl nav_mark
bind = ALT, T,   exec, GenshinHelper ctl nav_undo
bind = ALT, H,   exec, GenshinHelper ctl nav_guide
bind = ALT, E,   exec, GenshinHelper ctl nav_next
bind = ALT, F7,  exec, GenshinHelper ctl nav_layout
bind = ALT, X,   exec, GenshinHelper ctl nav_toggle
bind = ALT, F6,  exec, GenshinHelper ctl nav_unlock
bind = ALT, grave, exec, GenshinHelper ctl radar_toggle
```

Reload with `hyprctl reload`.

## niri

Add to `~/.config/niri/config.kdl`. `spawn` takes argv directly, so each CLI
argument is a separate quoted string:

```kdl
binds {
    Alt+F11 { spawn "GenshinHelper" "ctl" "sync"; }
    Alt+F12 { spawn "GenshinHelper" "ctl" "debug"; }
    Alt+Q   { spawn "GenshinHelper" "ctl" "switch"; }
    Alt+F   { spawn "GenshinHelper" "ctl" "nav_mark"; }
    Alt+T   { spawn "GenshinHelper" "ctl" "nav_undo"; }
    Alt+H   { spawn "GenshinHelper" "ctl" "nav_guide"; }
    Alt+E   { spawn "GenshinHelper" "ctl" "nav_next"; }
    Alt+F7  { spawn "GenshinHelper" "ctl" "nav_layout"; }
    Alt+X   { spawn "GenshinHelper" "ctl" "nav_toggle"; }
    Alt+F6  { spawn "GenshinHelper" "ctl" "nav_unlock"; }
    Alt+grave { spawn "GenshinHelper" "ctl" "radar_toggle"; }
}
```

If your compositor spells the backtick key differently, use its name for that
key or choose another binding; the action name stays `radar_toggle`.

## Opt-in evdev fallback (Hyprland, niri, sway)

Off by default. Enable it in `config.json`:

```json
{
  "linux_evdev_hotkeys": true,
  "linux_evdev_require_focus": true
}
```

The loaded path is printed at startup as `[Startup] Config: ...`. A binary run
from the checkout (`rust/target/...`) uses the repository `config.json`; an
installed Linux build uses
`${XDG_DATA_HOME:-$HOME/.local/share}/genshin-helper/config.json`. Override with
`--config <path>`. Editing the other file will not enable evdev.

`linux_evdev_hotkeys` must be `true` before the app touches `/dev/input`.
`linux_evdev_require_focus` defaults to `true`. On Hyprland the gate uses the
matched game window's `focusHistoryID` (so `steam_proton` / `Genshin Impact`
works); without that data it falls back to capture delivery, and if focus is
unknown it allows the chord and logs that `require_focus` could not be enforced.
Dropped chords are logged as `dropped <action>: game window is not focused`.
Set it to `false` to fire regardless of focus.

Startup logs list every opened keyboard by path and name, every skipped device
and why, and the number of parsed action chords. A matched chord logs one
debug line with the action name; raw key events are never logged.

### Permissions

The app opens `/dev/input/event*` read-only. On most distributions those nodes
are `root:input 0660`, so the user must be in the `input` group:

```bash
sudo usermod -aG input "$USER"
# log out and back in
```

NixOS:

```nix
users.users.<name>.extraGroups = [ "input" ];
```

Then rebuild/switch and log out/in. The app never runs as root for this, never
grabs devices (`EVIOCGRAB`), never writes to them, and never uses uinput. If
`/dev/input` is unreadable, it logs one warning with this hint and the
portal/CLI paths keep working.

### Privacy

The app can see raw key events from the keyboard devices it opens. It tracks
only Shift/Ctrl/Alt/Meta state and compares the physical keycode of each
non-modifier press against the configured chords. Every other event is
discarded immediately: no keycode, character, or text is logged, stored, or
sent anywhere. There is no keylogger buffer, no text input, and no network path
for key data.

### Behavior

- Multiple keyboards are read independently. Modifier state is per device, so a
  chord must use keys from the same keyboard.
- Hotplug is handled by rescanning `/dev/input` every 2 seconds.
- Autorepeat is ignored; a chord fires once per physical press.
- No key swallowing: the compositor and other applications still receive every
  key normally.
- Matching is by **physical evdev keycode** (`KEY_F11`, `KEY_F`, `KEY_GRAVE`),
  not by the character produced by the active layout. For example `alt+f`
  matches the physical F key position even if the layout produces another
  character.
- Bindings are read when the app starts. Restart the app after changing hotkeys
  while evdev is enabled.
- Chords using mouse buttons or keys without a standard evdev keycode are
  skipped by evdev; those actions remain available through the portal or CLI.

### Double-fire warning

Do not route the same action through more than one path at once:

- evdev plus a compositor `exec`/`global` bind,
- evdev plus another tool that synthesizes the key,
- or two evdev chords mapped to the same action.

Each physical press fires once per active path.

## Firefox extension (Linux)

The same `extension/` directory works in Firefox 128+ and Chromium. Firefox
uses the MV3 event page (`background.scripts`) while Chromium uses the Service
Worker; both point at `background.js`. The Firefox add-on ID is
`genshin-helper@tuannm26596.github.io`.

```bash
cargo build --release --manifest-path rust/Cargo.toml -p gh-app -p gh-host
scripts/register_firefox_native_host_linux.sh
```

Then open `about:debugging#/runtime/this-firefox`, load `extension/manifest.json`
as a temporary add-on, and open the HoYoLAB Interactive Map. See
`extension/README.md` for the full steps.

## Nix / wrapper note

Compositor `exec`/`spawn` does not necessarily inherit your interactive shell
environment. If the binary needs a wrapper for `LD_LIBRARY_PATH` or a Nix
profile, point the bind at that wrapper and keep the `ctl <action>` arguments.

## Safety

All paths are external and passive:

- no game memory reads or writes,
- no DLL/library injection or process hooking,
- no `SendInput`/`uinput`/synthetic key or mouse events,
- evdev opens keyboard event nodes read-only, never writes, never grabs
  (`EVIOCGRAB`), and discards non-chord key events immediately.

The CLI only calls the app's own action callbacks over loopback HTTP. The portal
and evdev paths call `HotkeyBackend::trigger()` directly.
