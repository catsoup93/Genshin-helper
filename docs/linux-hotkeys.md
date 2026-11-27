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

The portal GlobalShortcuts layer is optional and will call the same registered
callbacks. If it is unavailable, the CLI path above remains the source of truth.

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

The defaults above are only labels inside the app on Linux; the actual key
bindings live in your compositor config.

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
