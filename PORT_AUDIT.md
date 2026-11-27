# PORT_AUDIT.md — Linux port audit (Phase 1)

Status: **Phase 1 audit only. No Rust or extension code changed.**

- Branch: `linuxport` (clean before this document; based on `681c998`).
- Target: Linux / Wayland / Hyprland / NixOS without changing Windows behavior.
- Audit method: source/manifest inspection plus searches for `windows`, `cfg(windows)`, Win32 APIs, WGC, DXGI, GDI, `WH_KEYBOARD_LL`, layered windows, registry, scheduled tasks/UAC, native messaging, and Windows paths.
- `AGENTS.md` and `CLAUDE.md` were not modified.

## Verification status

`cargo check --workspace` could **not be run** in this environment:

```text
$ cargo check --workspace
zsh: command not found: cargo
$ rustc --version
zsh: command not found: rustc
```

The repository has no `flake.nix` / `shell.nix`; the devShell is external. Add the following to the NixOS devShell before Phase 2:

- `rustc` and `cargo` with Rust **>= 1.92** (workspace uses edition 2024).
- `clippy`, `rustfmt`, `cargo-nextest`.
- `pkg-config`.
- For later phases/tests: `ffmpeg` (`ffmpeg`/`ffprobe` are already used by the video CV tests), `pipewire`, `dbus`, `wayland`, `libxkbcommon`.

No compile claim is made for Phase 1.

## Classification legend

| Tag | Meaning |
| --- | --- |
| **P** | Portable logic: no OS ABI, reusable on Windows and Linux. |
| **P/F** | Mixed: portable core plus platform I/O in the same file/module; needs a split. |
| **IO** | Platform I/O: Win32/WinRT/DXGI/GDI/registry/task/desktop integration. |
| **PKG** | Packaging/build script or manifest; not runtime logic. |

## Executive summary

The codebase is already split well at the pure-logic level: `gh-core`, `gh-cv`, most of `gh-net`, and the rendering/layout parts of `gh-hud` are portable. The Windows dependency is concentrated in:

1. **`gh-win32`** — an entire crate of platform services (capture, hooks, UIPI, registry, tray, OCR, audio, locale, switcher, runtime).
2. **`gh-hud`** — mostly portable rendering, but its window host directly uses Win32 layered windows and `gh-win32`.
3. **`gh-app`** — the wiring layer directly imports `gh-win32` types and `windows` APIs in startup, tracking, diagnostics, logging and updater code.
4. **`gh-host`** — native-messaging stdio is portable, but launch/elevation uses `schtasks`, Windows creation flags and `.exe` paths.
5. **Packaging** — Inno Setup, PowerShell registration, native-host manifest and Windows release scripts.

The largest Phase 3 compile blocker is not a single API call: it is that **Windows code is not generally behind `#[cfg(windows)]`**. The whole `gh-win32` crate, plus large parts of `gh-hud`/`gh-app`, compile only on Windows today.

Existing portability seams already present:

- `gh-core::traits::{OcrProvider, ConflictAdvisor, LocaleProvider, TileProvider, ...}`.
- `gh-win32::switcher::SwitcherOps` + `SandboxSwitcherOps`.
- `gh-net::lan_companion` already has `#[cfg(windows)]` IP Helper and `#[cfg(not(windows))]` UDP IP detection.
- `gh-core::paths` already has Windows/XDG path resolution.
- `gh-core::atomic_io` already handles Windows and Unix retry error codes.
- `gh-cv/tests/e4_*` and `e5_*` already decode recorded video through `ffmpeg`; this is directly reusable for Phase 4.

## Detailed inventory

### `gh-core` — portable shared layer

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `src/assets.rs` | Dataset manifest verification, staging, promotion, rollback. | Uses portable filesystem I/O; no Win32. | **P** |
| `src/atomic_io.rs` | Temp-file + fsync + atomic replace with retry. | `cfg(windows)` retry codes 5/32/33; `cfg(unix)` codes 1/13/16. Already dual-platform. | **P** |
| `src/config.rs` | `config.json` schema/defaults. | Default HoYoLAB UA says `Windows NT 10.0`; data only, not an API dependency. | **P** |
| `src/frame.rs` | `FrameBuf`/`FrameView`, pixel formats, rects. | None. Core interchange used by capture/CV/HUD. | **P** |
| `src/i18n.rs` | VI/EN translator and `LocaleProvider` consumer. | Locale supplied through trait. | **P** |
| `src/lib.rs` | Shared constants/errors. | Contains Windows-oriented constants: `ELEVATED_TASK_NAME`, `SINGLE_INSTANCE_MUTEX`, `WM_APP_CAPTURE_AFFINITY`, `WDA_*`, native host name. Data-only, but semantically Windows-specific. | **P** (constants may be gated/renamed later) |
| `src/map_bridge.rs` | HoYoLAB pin parsing, cross-map affine mapping/export. | None. | **P** |
| `src/multimap.rs` | Multi-map dataset model/loader. | None. | **P** |
| `src/nav_controller.rs` | Sticky navigation target/collected-hold state machine. | None. | **P** |
| `src/npz.rs` | Pure-Rust NPZ/NPY reader/writer. | None. | **P** |
| `src/paths.rs` | Runtime path resolution: installed vs dev, data/cache/tiles/diagnostics. | `cfg(windows)` uses `%APPDATA%`/`%LOCALAPPDATA%`; `cfg(not(windows))` uses `XDG_DATA_HOME`/`HOME`. Already dual-platform. | **P** |
| `src/protocol.rs` | HTTP/WS/native-messaging DTOs, status schema, UIPI fields. | Wire-compatible with Windows extension; native messaging framing is portable. | **P** |
| `src/route_doc.rs` | Route document schema and local route library. | None. | **P** |
| `src/traits.rs` | Acyclic boundary traits (`OcrProvider`, `ConflictAdvisor`, `LocaleProvider`, `TileProvider`, `ServerCallbacks`, ...). | Defines the existing abstraction seams. | **P** |
| `src/tsp_route.rs` | TSP route planner/teleport splitting. | None. | **P** |
| `src/ui_layout.rs` | Unity CanvasScaler geometry, HDR clipping detector, borderless launch args. | Mentions Windows Auto-HDR/GDI; computations themselves are portable. | **P** |

### `gh-cv` — pure computer vision

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `src/lib.rs`, `image_io.rs` | CV entry points and image decode/encode. | None. | **P** |
| `src/global_relocator.rs` | Full-Teyvat RootSIFT/KD-tree relocation. | None. | **P** |
| `src/heading360.rs` | 360° camera cone/player arrow heading estimator. | None. | **P** |
| `src/locator.rs`, `locator/view_registration.rs` | Landmark/terrain locator and M-Map registration. | Uses `OcrProvider` trait; no direct Win32. | **P** |
| `src/map_state.rs` | Map (`M`) open/closed FSM and scene-cut detection. | None. | **P** |
| `src/minimap_tracker.rs` | Hybrid minimap tracker/FSM/worker. | None. | **P** |
| `src/tile_cache.rs` | Terrain tile LRU cache. | Uses `TileProvider` trait; no Win32. | **P** |
| `src/view_tracker.rs` | Anchor + phase-correlation view tracking. | None. | **P** |
| `src/zoom_slider.rs` | Zoom slider detector. | None. | **P** |
| `src/ops/*` | NCC, FFT, SIFT/ORB, color, morphology, warp, RANSAC, etc. | None. | **P** |
| `tests/e4_view_registration_video.rs`, `tests/e5_view_tracker_video.rs` | Run CV on recorded video via `ffmpeg`/`ffprobe`; optional labels/caches. | None (subprocess tool dependency only). | **P** / dev harness |
| Other `tests/*` | Oracle/parity/benchmark tests. | None. | **P** |

**Phase 4 note:** the video harness already exists in tests, but it is test-only and specialized to M-Map registration/tracking. Phase 4 can extract/reuse the ffmpeg frame source into a reusable CV/video runner rather than inventing a new decoder stack.

### `gh-net` — networking, sync, HTTP bridge

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `src/hd_assets.rs` | Non-blocking HoYoLAB HD tiles + underground overlays. | None. | **P** |
| `src/hoyolab_sync.rs` | Public HoYoLAB dataset hydration/version checks. | None. | **P** |
| `src/lan_companion.rs` | LAN companion HTTP/WS, PIN auth, QR, LAN IP detection. | `#[cfg(windows)]` IP Helper (`GetIpAddrTable`, `GetBestInterface`) vs `#[cfg(not(windows))]` UDP probe. Rest is portable. | **P/F** (small platform seam already present) |
| `src/pin_guide.rs` | Bilingual guide/pin metadata fetch/cache. | None. `%LOCALAPPDATA%` only appears in a comment/example. | **P** |
| `src/sync_server.rs` | Localhost `127.0.0.1:8765` HTTP/WS bridge, event ring, all app routes, hotkey routes. | None directly; talks to Windows behavior through `ConflictAdvisor`/`ServerCallbacks` traits. | **P** |
| `src/update_check.rs` | GitHub release check, SHA-256 verification, installer download. | Portable transport/integrity; installer artifact assumptions are Windows-specific and applied by `gh-app`. | **P** (policy split at app layer) |
| `src/lib.rs` | Module exports. | None. | **P** |
| `Cargo.toml` | Dependencies. | `windows` is already under `[target.'cfg(windows)'.dependencies]`. | **PKG** |

The extension <-> app link is already a localhost HTTP bridge (`127.0.0.1:8765`); it does not require native messaging to function.

### `gh-win32` — Windows platform integration crate

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `src/lib.rs` | Declares all Windows services. | Whole crate is Windows-only today; `windows = 0.62.2` unconditional. | **IO** |
| `src/capture.rs` | Screen/client capture, window discovery, foreground/occlusion classification, DPI/desktop setup. | GDI `BitBlt`/`SRCCOPY`, `CreateDIBSection`, monitor/user32 APIs, process/window enumeration; bridges to WGC. | **IO** + pure classifiers |
| `src/wgc_hdr.rs` | HDR monitor detection and Windows Graphics Capture `R16G16B16A16Float` monitor/window sessions. | DXGI `IDXGIOutput6`, D3D11, WinRT WGC, DWM/window APIs. | **IO** |
| `src/hdr_tonemap.rs` | Pure CPU scRGB FP16 -> SDR BGRA tonemapper. | None (despite WGC origin). Fully portable math. | **P** (candidate move out of `gh-win32`) |
| `src/hotkey.rs` | Global keyboard/mouse hook listener, bindings, trigger suppression. | `WH_KEYBOARD_LL`/`WH_MOUSE_LL`, `SetWindowsHookExW`, VK state, foreground gating. Pure event evaluation also lives here. | **IO** + pure state machine |
| `src/hotkey_conflicts.rs` | Hotkey parsing/scoring/conflict analysis and NVIDIA overlay remap. | `RegisterHotKey` probe, Toolhelp32 process list, HKCU `NVSPCAPS` registry read/write. Large pure key-map/conflict core. | **P/F** |
| `src/game_settings.rs` | UIPI/elevation checks, HoYoPlay registry lookup, borderless launch, WDA helpers, scheduled-task relaunch. | Security tokens, HKLM/HKCU registry, `schtasks`, `ShellExecuteW("runas")`, `SetWindowDisplayAffinity`, `CREATE_NO_WINDOW`. Pure evaluators/arg quoting/task XML matching. | **IO** + **P/F** |
| `src/sys_info.rs` | OS build, RAM/GPU/display/DPI diagnostics, Explorer reveal. | HKLM registry, display/DPI APIs, `explorer.exe`. Pure GPU filtering/DPI conversion. | **IO** + **P/F** |
| `src/audio.rs` | Chime synthesis and playback. | Pure WAV/PCM synthesis; `PlaySoundW` sink is WinMM. | **P/F** |
| `src/tray.rs` | System tray/icon/menu/tooltip. | `Shell_NotifyIconW`, hidden window/message loop, Win32 menus, `.ico` parsing. Menu/tooltip construction is portable data. | **IO** + **P/F** |
| `src/locale.rs` | System UI locale detection. | `GetUserDefaultLocaleName`, `GetUserDefaultUILanguage`. LANGID mapping is pure. | **P/F** |
| `src/runtime.rs` | High-resolution timer and single-instance mutex. | `timeBeginPeriod`, named Win32 mutex; shutdown POST is portable. | **IO** + **P/F** |
| `src/switcher.rs` | Game <-> browser focus switching. | `GetForegroundWindow`, `SetForegroundWindow`/`AttachThreadInput` via `WindowFinder`. Already has `SwitcherOps` seam + sandbox ops. | **P/F** |
| `src/win_ocr.rs` | In-process WinRT OCR. | WinRT `OcrEngine`, `SoftwareBitmap`, COM apartment. Text normalization/BGRA packing is portable. | **P/F** |
| `Cargo.toml` | Full Windows feature list. | `windows` unconditional with GDI/DXGI/D3D11/WinRT/registry/Security/Media/etc. | **PKG/IO** |

### `gh-hud` — overlay rendering and Windows layered hosts

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `src/lib.rs` | HUD module exports/errors. | Docs say Win32 `UpdateLayeredWindow`; `HudError::Win32`. | **P/F** |
| `src/layered.rs` | Reusable layered topmost/click-through window host, DIB surface, WDA refresh, hit-test/drag/resize. | `WS_EX_LAYERED`/`WS_EX_TRANSPARENT`/`WS_EX_NOACTIVATE`, `CreateDIBSection`, `UpdateLayeredWindow`, `SetWindowLongPtrW`, `SetWindowDisplayAffinity`, `WM_APP_CAPTURE_AFFINITY`. Pixel swizzle/geometry helpers are pure. | **IO** + **P/F** |
| `src/toast.rs` | Toast rendering, placement, fade timeline, live host. | Win32 layered host + `WM_APP`; timeline/placement/render are portable. | **P/F** |
| `src/nav_hud.rs` | Mini-HUD/Guide Card renderer, smoothers, layout, live host. | Layered host, `GetCursorPos`, `DestroyWindow`, WDA, `WindowFinder`. Most rendering/smoothing is portable. | **P/F** |
| `src/radar_map.rs` | Floating radar renderer/projection and live host. | Layered host, `GetCursorPos`, `WM_APP`; projection/scene/render logic portable. | **P/F** |
| `src/mmap_overlay.rs` | M-Map route overlay scene layout/render and live host. | Layered host + WDA mode switching; scene/layout/render portable. | **P/F** |
| `src/fonts.rs` | Font loading/shaping/rasterization. | Loads `%WINDIR%\Fonts`, falls back to `fontdb` system scan; uses `Win32LocaleProvider`. Rendering itself portable. | **P/F** |
| `src/diag_annotate.rs` | Diagnostic image annotation. | None. | **P** |
| `Cargo.toml` | Dependencies. | Unconditional `windows` + `gh-win32`. | **PKG/IO** |

### `gh-host` — native messaging host binary

| File/part | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| Native messaging framing/stdio | 4-byte LE framed JSON `ping`/`start_server`/`stop_server`. | None; portable stdio protocol. | **P** |
| HTTP client/status polling | Talks to `127.0.0.1:8765`. | None. | **P** |
| Launch path | Wakes via scheduled task then spawns desktop app. | `schtasks /run /tn GenshinHelper_Elevated`, `CREATE_NO_WINDOW`, `DETACHED_PROCESS`, `CommandExt`, `GenshinHelper.exe` candidate paths. | **IO** |
| `src/main.rs` | Full host implementation. | `#[cfg(windows)]` only around imports/launch blocks; Unix path would currently still use Windows `.exe`/task assumptions. | **P/F** |
| `Cargo.toml` | Minimal std-only host. | No `windows` crate; platform calls are process/command based. | **PKG** |

### `gh-app` — desktop app wiring

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `build.rs` | Embeds app icon/version resource on Windows. | `winresource`; already guarded by `CARGO_CFG_TARGET_OS == "windows"`. | **PKG** |
| `src/main.rs` | CLI/startup wiring, data hydration, capture/CV/HUD/server startup, tray, hotkeys, updater, shutdown. | `windows_subsystem`, direct `ShellExecuteW`, `Win32LocaleProvider`, `ScreenCapturer`, `WindowsOcrService`, `UnifiedHotkeyManager`, `SingleInstanceMutex`, `SystemTrayApp`, WGC/WDA, `WindowFinder`. | **P/F** (heavy wiring) |
| `src/state.rs` | Shared `AppState`, hotkey/action handlers, HUD/radar state, config saves, LAN payloads. | Stores/uses Windows types directly: capture, UIPI, hotkey manager, tray, audio, HUD HWNDs, `WindowFinder`, `WindowSwitcher`. | **P/F** (central coupling point) |
| `src/tracking_loop.rs` | 60 Hz heading / 20 Hz minimap / M-Map FSM, HUD sync, LAN push. | `ScreenCapturer`, per-window WGC, `WindowFinder`, UIPI checks, `HighResTimer`, WDA/overlay capture affinity. Core FSM/CV orchestration is portable. | **P/F** |
| `src/callbacks.rs` | HTTP server callbacks to app actions. | `WindowFinder`, `launch_genshin_borderless`, `WindowSwitcher`; conflict/hotkey services. | **P/F** |
| `src/diagnostics.rs` | Diagnostic bundle, UID/PII redaction, screenshots, ZIP. | `GetLocalTime`, `collect_display_topology`, `collect_os_env_info`, `probe_game_window_diag`, `ScreenCapturer`, elevation, `Win32LocaleProvider`, Explorer reveal. Bundle logic portable. | **P/F** |
| `src/log_buffer.rs` | In-memory tracing ring buffer. | `GetLocalTime`. | **P/F** |
| `src/updater.rs` | App update check/download/verify, install-on-exit, relaunch. | `ShellExecuteW`, `is_process_elevated`, Windows installer assets/`runas`, UAC policy. Download/SHA/state machine portable. | **P/F** |
| `src/config_watcher.rs` | Config hot reload + tray refresh. | `Win32LocaleProvider` for `"auto"` language. | **P/F** |
| `src/minimap_recorder.rs` | Record minimap frames to disk. | None. | **P** |
| `src/mmap_guide.rs` | Pure route-guidance scene selection. | None. | **P** |
| `src/mmap_view.rs` | M-Map view tracking wrapper. | Uses portable `gh-cv`; cursor is supplied by the caller. | **P** |
| `Cargo.toml` | App dependencies/build. | Unconditional `windows` + `gh-win32`; `winresource` build dependency. | **PKG/IO** |

### Extension (MV3)

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `manifest.json` | Permissions, pinned extension key, localhost host permissions. | `nativeMessaging` permission; `http://127.0.0.1:8765/*` and `http://localhost:8765/*`. Pinned key is platform-neutral. | **P** (native messaging optional on Linux) |
| `background.js` | Service worker: HTTP polling, state, optional native host launch. | `chrome.runtime.sendNativeMessage('com.genshinhelper.host', ...)` only when HTTP wake fails. Main path is HTTP. | **P/F** |
| `content_bridge.js`, `i18n_bridge.js`, `i18n.js`, `page_main.js`, `route_hook.js`, popup files | HoYoLAB page/UI bridge and popup. | Browser APIs only. | **P** |
| `README.md` | Documents native-host wake path. | Describes Windows Setup/native host. | **PKG/docs** |

**Constraint:** `extension/**` is immutable unless explicitly requested by the project invariants. No extension changes are planned for Phase 2/3.

### Installer / scripts / docs

| File | What it does | Windows touchpoint | Class |
| --- | --- | --- | --- |
| `installer/GenshinHelper.iss` | Inno Setup installer. | Registry native-host keys, `schtasks` elevated task, `taskkill`, Program Files, WMI, Windows uninstall keys, UAC. | **PKG/IO** |
| `installer/build_release.ps1` | Windows release build/Inno Setup driver. | PowerShell, `ISCC.exe`, Windows paths, registry uninstall detection. | **PKG** |
| `installer/native_host_manifest.json` | Chrome native host manifest. | `GenshinHelperHost.exe` path; Windows host registration. | **PKG** |
| `scripts/register_dev_native_host.ps1` | Registers dev native host and elevated task. | HKCU Chrome/Edge/Brave keys, Scheduled Task, `.exe` paths. | **PKG/IO** |
| `README.md`, `README.vi.md`, `docs/rust-migration-plan.md`, `rust/MAP.md`, `SECURITY.md` | Architecture/usage docs. | Describe Windows-only behavior. | **docs** |

These packaging files do not need to change for the Windows build; Linux packaging can be added separately in a later phase.

## Phase 2/3 implications

### 1. Three required traits are enough for the main path, but not for every platform service

The requested traits map cleanly to the largest subsystems:

| Trait | Windows implementation today | Portable callers |
| --- | --- | --- |
| `CaptureBackend` | `gh-win32::capture::{ScreenCapturer, WindowFinder}` + `wgc_hdr` | `gh-app::tracking_loop`, diagnostics |
| `HotkeyBackend` | `gh-win32::hotkey::UnifiedHotkeyManager` | `gh-app` startup/state, HTTP hotkey routes |
| `OverlayBackend` | `gh-hud::layered::LayeredWindowHost` and its owners (`nav_hud`, `radar_map`, `toast`, `mmap_overlay`) | `gh-app` state/tracking |

The rest of the platform coupling needs smaller seams or cfg gates, otherwise Phase 3 will still fail:

- **Locale**: `LocaleProvider` already exists; replace direct `Win32LocaleProvider` use in app/HUD with provider selection.
- **OCR**: `OcrProvider` already exists; on Linux return `Unimplemented`/`None` or use a future Linux OCR backend.
- **Conflict analysis**: `ConflictAdvisor` already exists; Linux can return “unsupported” for registry remap while keeping pure hotkey parsing.
- **Desktop services**: tray, audio sink, single-instance, foreground/window switching, Explorer/open-file, elevation, clock are separate concerns. They should not be forced into the three required traits; use small `#[cfg]` implementations or additional platform traits.
- **Diagnostics**: timestamp and Windows hardware/display probes must be abstracted; the bundle writer itself is portable.

### 2. Windows code must be moved, not rewritten

Preserve behavior exactly when moving behind traits:

- Capture: plain GDI `SRCCOPY`, never `CAPTUREBLT`; 4-slot DIB pool; WGC HDR fallback; per-window WGC semantics.
- Hotkeys: `WH_KEYBOARD_LL`/`WH_MOUSE_LL`, trigger-only suppression, foreground gating, zero `SendInput`.
- Overlay: layered non-activating topmost windows, `WS_EX_TRANSPARENT` click-through, edit-mode toggling, 2 s WDA refresh, `WM_APP_CAPTURE_AFFINITY`.
- Elevation: scheduled task verification, `ShellExecuteW("runas")`, UAC gating.
- Native host: `schtasks` wake path and Windows filename fallbacks.

### 3. Expected Phase 3 compile blockers

1. `gh-win32` has no `#[cfg]` wall at crate/module level.
2. `gh-hud` imports `windows` and `gh-win32` unconditionally; `LayeredWindowHost` is compiled on all targets.
3. `gh-app` imports `windows` and `gh-win32` in `main`, `state`, `tracking_loop`, `callbacks`, `diagnostics`, `log_buffer`, `updater`, `config_watcher`.
4. `gh-app/build.rs` is already target-guarded, but `winresource` remains an unconditional build-dependency.
5. `gh-host` has partial cfg gates, but still has Windows-only launch assumptions and `.exe` candidate names.
6. `gh-core` compiles on Unix today for paths/atomic I/O, but Windows-only constants/docs remain mixed into shared modules.
7. `gh-net` is already the closest to Linux-ready; only LAN IP detection is platform-specific.
8. `gh-cv` is platform-neutral and should not be touched for compile purposes.

### 4. Linux backends required later (do not invent APIs now)

- Phase 3: Unix stubs returning `CoreError::Unimplemented`, plus cfg gates for elevation/registry/scheduled-task/tray/HUD/hotkeys.
- Phase 4: `xdg-desktop-portal` ScreenCast + PipeWire implementation of `CaptureBackend`, feeding existing `FrameBuf`/`FrameView` into `gh-cv`.
- Phase 5: local action dispatch through CLI flags and/or the existing localhost HTTP server; Hyprland binds exec those entry points. No global hook on Linux.
- Phase 6: `wlr-layer-shell` overlay host via `smithay-client-toolkit`, empty input region for click-through; keep extension <-> app on `127.0.0.1:8765`.

Exact crate versions/APIs for `ashpd`, `pipewire`, and `smithay-client-toolkit` must be verified against docs.rs before implementation. They are **not** currently in `Cargo.lock`.

## What Phase 1 deliberately did not do

- No Rust source changes.
- No Cargo manifest/lock changes.
- No extension changes.
- No installer/script changes.
- No `AGENTS.md` or `CLAUDE.md` changes.
