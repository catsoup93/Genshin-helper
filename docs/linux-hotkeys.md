# Linux hotkeys (external, passive)

On Linux/Wayland the app does **not** install low-level input hooks and does not
send synthetic input to the game. Instead, every action is exposed through a
small CLI client that asks the already-running app to invoke the same callback
used by the native hotkey backend.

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
| Hyprland (XDPH) | Registers actions but ignores `preferred_trigger` and does not bind keys itself. | Run `hyprctl globalshortcuts`, then add a `global` bind for each action. |
| niri | No GlobalShortcuts backend in the common portal stack. | Use the CLI binds below. |
| sway / wlroots | Usually no GlobalShortcuts backend (XDPH only if installed/selected). | Use the CLI binds below. |
| GNOME | Depends on the installed `xdg-desktop-portal` backend; if GlobalShortcuts is absent the app falls back. | Use the desktop shortcut UI if present, otherwise CLI binds. |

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

## Nix / wrapper note

Compositor `exec`/`spawn` does not necessarily inherit your interactive shell
environment. If the binary needs a wrapper for `LD_LIBRARY_PATH` or a Nix
profile, point the bind at that wrapper and keep the `ctl <action>` arguments.

## Safety

All paths are external and passive:

- no game memory reads or writes,
- no DLL/library injection or process hooking,
- no `SendInput`/`uinput`/synthetic key or mouse events.

The CLI only calls the app's own action callbacks over loopback HTTP.
