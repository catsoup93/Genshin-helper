//! Opt-in Linux evdev hotkey fallback.
//!
//! This module is only started when `linux_evdev_hotkeys` is true. It opens
//! `/dev/input/event*` keyboard devices **read-only** (`File::open` followed by
//! `RawDevice::from_fd`, never `RawDevice::open`, never `EVIOCGRAB`, never
//! uinput), matches only the configured physical-keycode chords, and calls
//! [`HotkeyBackend::trigger`].
//!
//! Key events are never logged, stored, or forwarded. The only per-device state
//! is a four-bit modifier mask; non-chord keycodes are compared and discarded
//! immediately.

use evdev::raw_stream::RawDevice;
use evdev::{EventType, KeyCode, SynchronizationCode};
use gh_core::config::AppConfig;
use gh_core::platform::{HotkeyBackend, WindowQuery};
use gh_net::sync_server::HOTKEY_ACTIONS;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MOD_SHIFT: u8 = 1 << 0;
const MOD_ALT: u8 = 1 << 1;
const MOD_CTRL: u8 = 1 << 2;
const MOD_META: u8 = 1 << 3;

const SCAN_INTERVAL: Duration = Duration::from_secs(2);

/// Starts the opt-in evdev supervisor on its own thread.
pub fn spawn(
    hotkey: Arc<dyn HotkeyBackend>,
    window_query: Arc<dyn WindowQuery>,
    config: AppConfig,
    shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let chords = build_chords(&config);
    if chords.is_empty() {
        tracing::info!(
            target: "gh_app::hotkeys",
            "[Hotkeys] evdev: no physical keyboard chords configured; idle"
        );
        return;
    }

    let supervisor = Supervisor {
        hotkey,
        window_query,
        chords: Arc::new(chords),
        require_focus: config.linux_evdev_require_focus,
        active: Arc::new(Mutex::new(HashSet::new())),
        ignored: HashSet::new(),
        warned: false,
        no_devices_logged: false,
        last_count: 0,
    };
    let spawn_result = std::thread::Builder::new()
        .name("gh-evdev-hotkeys".to_owned())
        .spawn(move || supervisor.run(shutdown));
    if let Err(err) = spawn_result {
        tracing::warn!(
            target: "gh_app::hotkeys",
            "[Hotkeys] evdev: could not start supervisor thread: {err}"
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Chord {
    modifiers: u8,
    key: u16,
}

/// Per-keyboard parser state. Deliberately contains only the modifier mask;
/// non-chord keycodes are not retained.
#[derive(Default)]
struct KeyState {
    modifiers: u8,
}

impl KeyState {
    /// Returns the action for a completed chord. `value` is the raw evdev key
    /// value: 1 = press, 2 = autorepeat, 0 = release.
    fn handle_key<'a>(
        &mut self,
        key: KeyCode,
        value: i32,
        chords: &'a HashMap<Chord, String>,
    ) -> Option<&'a str> {
        match value {
            0 => {
                if let Some(bit) = modifier_bit(key) {
                    self.modifiers &= !bit;
                }
                None
            }
            1 => {
                if let Some(bit) = modifier_bit(key) {
                    self.modifiers |= bit;
                    return None;
                }
                let chord = Chord {
                    modifiers: self.modifiers,
                    key: key.code(),
                };
                chords.get(&chord).map(String::as_str)
            }
            // Autorepeat and any other value never re-fire a chord.
            _ => None,
        }
    }
}

struct Supervisor {
    hotkey: Arc<dyn HotkeyBackend>,
    window_query: Arc<dyn WindowQuery>,
    chords: Arc<HashMap<Chord, String>>,
    require_focus: bool,
    active: Arc<Mutex<HashSet<PathBuf>>>,
    ignored: HashSet<PathBuf>,
    warned: bool,
    no_devices_logged: bool,
    last_count: usize,
}

impl Supervisor {
    fn run(mut self, shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                return;
            }
            let count = self.scan();
            if count != self.last_count {
                if count > 0 {
                    tracing::info!(
                        target: "gh_app::hotkeys",
                        "[Hotkeys] evdev: listening on {count} keyboard device(s)"
                    );
                }
                self.last_count = count;
            }
            if count == 0 && !self.no_devices_logged && !self.warned {
                tracing::info!(
                    target: "gh_app::hotkeys",
                    "[Hotkeys] evdev: no keyboard devices found yet; will keep scanning"
                );
                self.no_devices_logged = true;
            }

            for _ in 0..(SCAN_INTERVAL.as_millis() / 100) as usize {
                if *shutdown.borrow() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn scan(&mut self) -> usize {
        let entries = match std::fs::read_dir("/dev/input") {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                self.warn_permission(&err);
                return 0;
            }
            Err(err) => {
                self.warn_once(&format!(
                    "cannot read /dev/input ({err}); evdev hotkeys will stay idle"
                ));
                return 0;
            }
        };

        // Drop ignored paths that no longer exist so a reused event node can be
        // checked again after a device is replaced.
        self.ignored.retain(|path| path.exists());

        let mut count = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with("event")
            {
                continue;
            }
            if lock(&self.active).contains(&path) {
                count += 1;
                continue;
            }
            if self.ignored.contains(&path) {
                continue;
            }

            match open_keyboard(&path) {
                Ok(Some(device)) => {
                    lock(&self.active).insert(path.clone());
                    self.spawn_reader(device, path);
                    count += 1;
                }
                Ok(None) => {
                    self.ignored.insert(path);
                }
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    self.warn_permission(&err);
                }
                Err(_) => {
                    // Device disappeared mid-scan or is otherwise transient;
                    // retry on the next scan.
                }
            }
        }
        count
    }

    fn spawn_reader(&self, device: RawDevice, path: PathBuf) {
        let hotkey = Arc::clone(&self.hotkey);
        let window_query = Arc::clone(&self.window_query);
        let chords = Arc::clone(&self.chords);
        let require_focus = self.require_focus;
        let active = Arc::clone(&self.active);
        let path_for_reader = path.clone();
        let spawn_result = std::thread::Builder::new()
            .name("gh-evdev-reader".to_owned())
            .spawn(move || {
                read_device(device, &chords, &hotkey, &window_query, require_focus);
                lock(&active).remove(&path_for_reader);
            });
        if spawn_result.is_err() {
            lock(&self.active).remove(&path);
        }
    }

    fn warn_permission(&mut self, err: &io::Error) {
        self.warn_once(&format!(
            "cannot open input devices ({err}); add your user to the 'input' group (NixOS: users.users.<name>.extraGroups = [ \"input\" ]; then log out/in) to enable evdev hotkeys"
        ));
    }

    fn warn_once(&mut self, message: &str) {
        if self.warned {
            return;
        }
        self.warned = true;
        tracing::warn!(
            target: "gh_app::hotkeys",
            "[Hotkeys] evdev: {message}"
        );
    }
}

fn open_keyboard(path: &Path) -> io::Result<Option<RawDevice>> {
    // Read-only: File::open never requests write access. Do not use
    // RawDevice::open here because it first tries read/write.
    let file = File::open(path)?;
    let fd: OwnedFd = file.into();
    let device = RawDevice::from_fd(fd)?;
    Ok(is_keyboard(&device).then_some(device))
}

fn is_keyboard(device: &RawDevice) -> bool {
    let Some(keys) = device.supported_keys() else {
        return false;
    };
    keys.contains(KeyCode::KEY_A)
        && keys.contains(KeyCode::KEY_Z)
        && keys.contains(KeyCode::KEY_SPACE)
        && keys.contains(KeyCode::KEY_ENTER)
}

fn read_device(
    mut device: RawDevice,
    chords: &HashMap<Chord, String>,
    hotkey: &Arc<dyn HotkeyBackend>,
    window_query: &Arc<dyn WindowQuery>,
    require_focus: bool,
) {
    let mut state = KeyState::default();
    loop {
        let events = match device.fetch_events() {
            Ok(events) => events,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for event in events {
            if event.event_type() == EventType::SYNCHRONIZATION
                && event.code() == SynchronizationCode::SYN_DROPPED.0
            {
                // The kernel ring buffer overflowed; releases may have been
                // lost. Drop the modifier mask rather than firing on a stuck
                // modifier.
                state.modifiers = 0;
                continue;
            }
            if event.event_type() != EventType::KEY {
                // Discard non-key events immediately.
                continue;
            }
            let key = KeyCode::new(event.code());
            if let Some(action) = state.handle_key(key, event.value(), chords) {
                if require_focus && !game_focused(window_query) {
                    continue;
                }
                let _ = hotkey.trigger(action);
            }
        }
    }
}

fn game_focused(window_query: &Arc<dyn WindowQuery>) -> bool {
    window_query
        .find_game_window(&crate::state::WINDOW_TITLES, false)
        .is_some_and(|window| window_query.is_window_foreground(window.id))
}

fn modifier_bit(key: KeyCode) -> Option<u8> {
    match key {
        KeyCode::KEY_LEFTSHIFT | KeyCode::KEY_RIGHTSHIFT => Some(MOD_SHIFT),
        KeyCode::KEY_LEFTALT | KeyCode::KEY_RIGHTALT => Some(MOD_ALT),
        KeyCode::KEY_LEFTCTRL | KeyCode::KEY_RIGHTCTRL => Some(MOD_CTRL),
        KeyCode::KEY_LEFTMETA | KeyCode::KEY_RIGHTMETA => Some(MOD_META),
        _ => None,
    }
}

fn build_chords(config: &AppConfig) -> HashMap<Chord, String> {
    let mut chords = HashMap::new();
    let mut skipped = 0usize;
    for action in HOTKEY_ACTIONS {
        let hotkey = crate::state::get_hotkey_field(config, action);
        if let Some(chord) = parse_chord(&hotkey) {
            chords.insert(chord, action.to_owned());
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        tracing::info!(
            target: "gh_app::hotkeys",
            "[Hotkeys] evdev: skipped {skipped} action(s) without a physical keyboard chord"
        );
    }
    chords
}

fn parse_chord(hotkey: &str) -> Option<Chord> {
    let mut modifiers = 0u8;
    let mut key = None;

    for token in hotkey
        .split('+')
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        match token.to_ascii_lowercase().as_str() {
            "alt" | "menu" | "option" => modifiers |= MOD_ALT,
            "ctrl" | "control" => modifiers |= MOD_CTRL,
            "shift" => modifiers |= MOD_SHIFT,
            "super" | "meta" | "logo" | "win" | "cmd" => modifiers |= MOD_META,
            // We do not track NumLock state; refuse an ambiguous Num chord.
            "num" => return None,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(keycode_for(token)?);
            }
        }
    }

    let key = key?;
    Some(Chord {
        modifiers,
        key: key.code(),
    })
}

fn keycode_for(raw: &str) -> Option<KeyCode> {
    let lower = raw.trim().to_ascii_lowercase();

    if lower.len() == 1 {
        let ch = lower.chars().next()?;
        if ch.is_ascii_lowercase() {
            // KEY_A..KEY_Z are contiguous in the Linux input keycode table.
            return Some(KeyCode::new(
                KeyCode::KEY_A.code() + (ch as u8 - b'a') as u16,
            ));
        }
        match ch {
            '0' => return Some(KeyCode::KEY_0),
            '1'..='9' => {
                return Some(KeyCode::new(
                    KeyCode::KEY_1.code() + (ch as u8 - b'1') as u16,
                ));
            }
            // Fall through to the named punctuation table (for example "`").
            _ => {}
        }
    }

    if let Some(number) = lower.strip_prefix('f').and_then(|v| v.parse::<u8>().ok()) {
        return match number {
            1 => Some(KeyCode::KEY_F1),
            2 => Some(KeyCode::KEY_F2),
            3 => Some(KeyCode::KEY_F3),
            4 => Some(KeyCode::KEY_F4),
            5 => Some(KeyCode::KEY_F5),
            6 => Some(KeyCode::KEY_F6),
            7 => Some(KeyCode::KEY_F7),
            8 => Some(KeyCode::KEY_F8),
            9 => Some(KeyCode::KEY_F9),
            10 => Some(KeyCode::KEY_F10),
            11 => Some(KeyCode::KEY_F11),
            12 => Some(KeyCode::KEY_F12),
            13..=24 => Some(KeyCode::new(
                KeyCode::KEY_F13.code() + u16::from(number - 13),
            )),
            _ => None,
        };
    }

    match lower.as_str() {
        "`" | "grave" | "backtick" => Some(KeyCode::KEY_GRAVE),
        "space" => Some(KeyCode::KEY_SPACE),
        "enter" | "return" => Some(KeyCode::KEY_ENTER),
        "tab" => Some(KeyCode::KEY_TAB),
        "esc" | "escape" => Some(KeyCode::KEY_ESC),
        "backspace" => Some(KeyCode::KEY_BACKSPACE),
        "delete" | "del" => Some(KeyCode::KEY_DELETE),
        "insert" | "ins" => Some(KeyCode::KEY_INSERT),
        "home" => Some(KeyCode::KEY_HOME),
        "end" => Some(KeyCode::KEY_END),
        "pageup" | "pgup" => Some(KeyCode::KEY_PAGEUP),
        "pagedown" | "pgdn" => Some(KeyCode::KEY_PAGEDOWN),
        "up" => Some(KeyCode::KEY_UP),
        "down" => Some(KeyCode::KEY_DOWN),
        "left" => Some(KeyCode::KEY_LEFT),
        "right" => Some(KeyCode::KEY_RIGHT),
        "minus" | "-" => Some(KeyCode::KEY_MINUS),
        "equal" | "=" => Some(KeyCode::KEY_EQUAL),
        "comma" | "," => Some(KeyCode::KEY_COMMA),
        "period" | "dot" | "." => Some(KeyCode::KEY_DOT),
        "slash" | "/" => Some(KeyCode::KEY_SLASH),
        "semicolon" | ";" => Some(KeyCode::KEY_SEMICOLON),
        "apostrophe" | "quote" | "'" => Some(KeyCode::KEY_APOSTROPHE),
        "bracketleft" | "[" => Some(KeyCode::KEY_LEFTBRACE),
        "bracketright" | "]" => Some(KeyCode::KEY_RIGHTBRACE),
        "backslash" | "\\" => Some(KeyCode::KEY_BACKSLASH),
        "print" | "printscreen" | "sysrq" => Some(KeyCode::KEY_SYSRQ),
        "pause" => Some(KeyCode::KEY_PAUSE),
        _ => None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(modifiers: u8, key: KeyCode) -> Chord {
        Chord {
            modifiers,
            key: key.code(),
        }
    }

    #[test]
    fn default_hotkeys_parse_to_physical_chords() {
        let config = AppConfig::default();
        let chords = build_chords(&config);
        assert_eq!(chords.len(), HOTKEY_ACTIONS.len());
        assert_eq!(
            chords.get(&chord(MOD_ALT, KeyCode::KEY_F11)).map(String::as_str),
            Some("sync")
        );
        assert_eq!(
            chords.get(&chord(MOD_ALT, KeyCode::KEY_GRAVE)).map(String::as_str),
            Some("radar_toggle")
        );
        assert!(parse_chord("alt+mouse4").is_none());
        assert!(parse_chord("alt+shift+f").is_some());
    }

    #[test]
    fn non_chord_keys_are_not_retained() {
        let chords = HashMap::from([(chord(MOD_ALT, KeyCode::KEY_F11), "sync".to_owned())]);
        let mut state = KeyState::default();

        for key in [
            KeyCode::KEY_A,
            KeyCode::KEY_B,
            KeyCode::KEY_1,
            KeyCode::KEY_ENTER,
            KeyCode::KEY_SPACE,
            KeyCode::KEY_GRAVE,
        ] {
            assert_eq!(state.handle_key(key, 1, &chords), None);
            assert_eq!(state.handle_key(key, 0, &chords), None);
        }

        assert_eq!(state.modifiers, 0);
        // The state is only a bitmask; no keycode or text buffer exists.
        assert_eq!(std::mem::size_of::<KeyState>(), std::mem::size_of::<u8>());
    }

    #[test]
    fn chord_fires_once_and_repeats_are_ignored() {
        let chords = HashMap::from([(chord(MOD_ALT, KeyCode::KEY_F11), "sync".to_owned())]);
        let mut state = KeyState::default();
        assert_eq!(state.handle_key(KeyCode::KEY_LEFTALT, 1, &chords), None);
        assert_eq!(
            state.handle_key(KeyCode::KEY_F11, 1, &chords),
            Some("sync")
        );
        assert_eq!(state.handle_key(KeyCode::KEY_F11, 2, &chords), None);
        assert_eq!(state.handle_key(KeyCode::KEY_F11, 2, &chords), None);
        assert_eq!(
            state.handle_key(KeyCode::KEY_LEFTALT, 0, &chords),
            None
        );
        assert_eq!(state.modifiers, 0);
    }

    #[test]
    fn modifier_state_is_per_keyboard() {
        let chords = HashMap::from([(chord(MOD_ALT, KeyCode::KEY_F11), "sync".to_owned())]);
        let mut keyboard_a = KeyState::default();
        let mut keyboard_b = KeyState::default();

        assert_eq!(
            keyboard_a.handle_key(KeyCode::KEY_LEFTALT, 1, &chords),
            None
        );
        assert_eq!(
            keyboard_b.handle_key(KeyCode::KEY_F11, 1, &chords),
            None,
            "modifiers from another device must not combine"
        );
        assert_eq!(
            keyboard_a.handle_key(KeyCode::KEY_F11, 1, &chords),
            Some("sync")
        );
    }
}
