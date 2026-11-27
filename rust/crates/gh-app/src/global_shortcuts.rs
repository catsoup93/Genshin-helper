//! Linux `org.freedesktop.portal.GlobalShortcuts` integration.
//!
//! The app registers every [`HOTKEY_ACTIONS`] entry with its in-app default as
//! the preferred trigger. Portal activations call
//! [`HotkeyBackend::trigger`], i.e. the exact callback registered by the native
//! hotkey backend. No input is synthesized or captured inside this process.
//!
//! If the portal or a backend is unavailable, the task logs once and exits; the
//! `ctl` CLI path (and, later, the opt-in evdev path) remains available.

use ashpd::AppID;
use ashpd::desktop::global_shortcuts::{
    BindShortcutsOptions, GlobalShortcuts, NewShortcut,
};
use gh_core::config::AppConfig;
use gh_core::platform::HotkeyBackend;
use gh_net::sync_server::HOTKEY_ACTIONS;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Reverse-DNS ID registered with `org.freedesktop.host.portal.Registry`.
///
/// Override with `GH_PORTAL_APP_ID` for a differently packaged build. The ID
/// should have a matching `<id>.desktop` file; see `docs/linux-hotkeys.md`.
pub const PORTAL_APP_ID: &str = "io.github.tuanminh26596.GenshinHelper";

/// Starts the portal listener on its own thread/runtime.
///
/// Returns immediately. A missing portal, a rejected registration, or a closed
/// session produces exactly one warning and leaves the CLI path untouched.
pub fn spawn(hotkey: Arc<dyn HotkeyBackend>, shutdown: tokio::sync::watch::Receiver<bool>) {
    let result = std::thread::Builder::new()
        .name("gh-global-shortcuts".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    warn_unavailable(&format!("tokio runtime: {err}"));
                    return;
                }
            };
            if let Err(err) = runtime.block_on(run(hotkey, shutdown)) {
                warn_unavailable(&err);
            }
        });
    if let Err(err) = result {
        warn_unavailable(&format!("could not start portal thread: {err}"));
    }
}

fn warn_unavailable(reason: &str) {
    tracing::warn!(
        target: "gh_app::hotkeys",
        "[Hotkeys] GlobalShortcuts unavailable: {reason}; falling back to the external ctl path"
    );
}

async fn run(
    hotkey: Arc<dyn HotkeyBackend>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    use futures_util::StreamExt;

    let app_id = portal_app_id()?;
    ensure_desktop_entry(app_id.as_ref())?;
    let connection = ashpd::zbus::Connection::session()
        .await
        .map_err(|err| format!("session bus: {err}"))?;

    // Host (unsandboxed) applications must associate this D-Bus peer with the
    // app ID before making any portal call.
    if let Err(err) =
        ashpd::register_host_app_with_connection(connection.clone(), app_id.clone()).await
    {
        let err = err.to_string();
        if err.contains("App info not found") {
            return Err(format!(
                "host app registration for {app_id}: {err}. Install a {app_id}.desktop file in ~/.local/share/applications with Exec=<absolute path to GenshinHelper> (template: linux/{app_id}.desktop)"
            ));
        }
        return Err(format!("host app registration for {app_id}: {err}"));
    }

    let portal = GlobalShortcuts::with_connection(connection)
        .await
        .map_err(|err| format!("portal: {err}"))?;
    let version = portal.version();
    let session = portal
        .create_session(Default::default())
        .await
        .map_err(|err| format!("create session: {err}"))?;

    // Subscribe before prompting so an early activation is not missed.
    let mut activated = portal
        .receive_activated()
        .await
        .map_err(|err| format!("Activated signal: {err}"))?;

    let shortcuts = build_shortcuts();
    let bound = portal
        .bind_shortcuts(
            &session,
            &shortcuts,
            None,
            BindShortcutsOptions::default(),
        )
        .await
        .map_err(|err| format!("bind shortcuts: {err}"))?
        .response()
        .map_err(|err| format!("bind response: {err}"))?;

    if bound.shortcuts().is_empty() {
        let _ = tokio::time::timeout(Duration::from_millis(500), session.close()).await;
        return Err("portal returned no bound shortcuts".to_owned());
    }

    let ids: Vec<&str> = bound
        .shortcuts()
        .iter()
        .map(|shortcut| shortcut.id())
        .collect();
    tracing::info!(
        target: "gh_app::hotkeys",
        app_id = %app_id,
        version,
        requested = shortcuts.len(),
        bound = bound.shortcuts().len(),
        "[Hotkeys] GlobalShortcuts registered {}/{} action(s) for {app_id} (portal v{version})",
        bound.shortcuts().len(),
        shortcuts.len()
    );
    tracing::info!(
        target: "gh_app::hotkeys",
        "[Hotkeys] GlobalShortcuts ids: {}",
        ids.join(", ")
    );
    let triggers: Vec<String> = bound
        .shortcuts()
        .iter()
        .filter_map(|shortcut| {
            let trigger = shortcut.trigger_description();
            (!trigger.is_empty()).then(|| format!("{}={trigger}", shortcut.id()))
        })
        .collect();
    if !triggers.is_empty() {
        tracing::info!(
            target: "gh_app::hotkeys",
            "[Hotkeys] GlobalShortcuts triggers: {}",
            triggers.join(", ")
        );
    }

    loop {
        tokio::select! {
            event = activated.next() => {
                match event {
                    Some(event) => {
                        let action = event.shortcut_id();
                        if !hotkey.trigger(action) {
                            tracing::debug!(
                                target: "gh_app::hotkeys",
                                action,
                                "[Hotkeys] portal activation ignored (disabled or unknown)"
                            );
                        }
                    }
                    None => return Err("Activated signal stream ended".to_owned()),
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }

    let _ = tokio::time::timeout(Duration::from_millis(500), session.close()).await;
    Ok(())
}

/// Makes sure the host-app registry can resolve `app_id` to a desktop entry.
///
/// Writes an app-managed `$XDG_DATA_HOME/applications/<app_id>.desktop` using
/// the currently running executable. Existing user/package desktop entries are
/// never overwritten unless they carry the `X-GenshinHelper-Managed` marker.
fn ensure_desktop_entry(app_id: &str) -> Result<(), String> {
    let data_home = desktop_data_home()?;
    let app_dir = data_home.join("applications");
    let path = app_dir.join(format!("{app_id}.desktop"));
    let executable = std::env::current_exe()
        .map_err(|err| format!("could not resolve current executable: {err}"))?;
    let content = desktop_entry_content(&executable);

    if path.is_file() {
        let existing = std::fs::read_to_string(&path)
            .map_err(|err| format!("could not read {}: {err}", path.display()))?;
        if !existing.contains("X-GenshinHelper-Managed=true") {
            // User/packager managed: leave it alone.
            return Ok(());
        }
        if existing == content {
            return Ok(());
        }
    } else if desktop_entry_exists_in_data_dirs(app_id) {
        return Ok(());
    }

    std::fs::create_dir_all(&app_dir)
        .map_err(|err| format!("could not create {}: {err}", app_dir.display()))?;
    std::fs::write(&path, content)
        .map_err(|err| format!("could not write {}: {err}", path.display()))?;
    tracing::info!(
        target: "gh_app::hotkeys",
        path = %path.display(),
        "[Hotkeys] installed portal desktop entry"
    );
    Ok(())
}

fn desktop_data_home() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set; cannot install the portal desktop entry".to_owned())?;
    Ok(home.join(".local").join("share"))
}

fn desktop_entry_exists_in_data_dirs(app_id: &str) -> bool {
    let dirs = std::env::var_os("XDG_DATA_DIRS")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        });
    dirs.into_iter().any(|dir| {
        dir.join("applications")
            .join(format!("{app_id}.desktop"))
            .is_file()
    })
}

fn desktop_entry_content(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.5\n\
         Name=Genshin Helper\n\
         Comment=Passive Genshin Impact minimap tracking and HoYoLAB map sync\n\
         Exec={}\n\
         Terminal=false\n\
         Categories=Utility;\n\
         StartupNotify=false\n\
         X-GenshinHelper-Managed=true\n",
        desktop_exec(executable)
    )
}

fn desktop_exec(executable: &Path) -> String {
    let raw = executable.to_string_lossy();
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$");
    format!("\"{escaped}\"")
}

fn portal_app_id() -> Result<AppID, String> {
    let raw = std::env::var("GH_PORTAL_APP_ID").unwrap_or_else(|_| PORTAL_APP_ID.to_owned());
    let raw = raw.trim();
    raw.parse::<AppID>()
        .map_err(|err| format!("invalid app id {raw:?}: {err}"))
}

fn build_shortcuts() -> Vec<NewShortcut> {
    let defaults = AppConfig::default();
    HOTKEY_ACTIONS
        .iter()
        .map(|action| {
            let mut shortcut = NewShortcut::new(*action, action_description(action));
            let hotkey = crate::state::get_hotkey_field(&defaults, action);
            if let Some(trigger) = portal_trigger(&hotkey) {
                shortcut = shortcut.preferred_trigger(Some(trigger.as_str()));
            }
            shortcut
        })
        .collect()
}

fn action_description(action: &str) -> &'static str {
    match action {
        "sync" => "Sync position and mark on the HoYoLAB map",
        "debug" => "Capture a diagnostics bundle",
        "switch" => "Switch focus between the game and the map tab",
        "nav_mark" => "Mark a navigation point",
        "nav_undo" => "Undo the last navigation mark",
        "nav_guide" => "Toggle the route guide card",
        "nav_next" => "Advance to the next route step",
        "nav_layout" => "Toggle HUD layout edit mode",
        "nav_toggle" => "Toggle the Mini-HUD",
        "nav_unlock" => "Cancel the current target lock",
        "radar_toggle" => "Toggle the Live Radar",
        _ => "Genshin Helper action",
    }
}

/// Converts an in-app hotkey (`alt+f11`, `alt+\``) to the XDG shortcuts
/// specification format (`ALT+F11`, `ALT+grave`).
fn portal_trigger(app_hotkey: &str) -> Option<String> {
    let mut modifiers = Vec::new();
    let mut key = None;

    for token in app_hotkey
        .split('+')
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        match token.to_ascii_lowercase().as_str() {
            "alt" | "menu" => modifiers.push("ALT"),
            "ctrl" | "control" => modifiers.push("CTRL"),
            "shift" => modifiers.push("SHIFT"),
            "num" => modifiers.push("NUM"),
            "super" | "meta" | "logo" | "win" => modifiers.push("LOGO"),
            _ => key = Some(portal_key(token)?),
        }
    }

    let key = key?;
    if modifiers.is_empty() {
        Some(key)
    } else {
        Some(format!("{}+{key}", modifiers.join("+")))
    }
}

fn portal_key(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(digits) = lower.strip_prefix('f')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!("F{digits}"));
    }
    if lower.len() == 1 && lower.chars().all(|c| c.is_ascii_alphabetic()) {
        return Some(lower);
    }
    if !lower.is_empty() && lower.chars().all(|c| c.is_ascii_digit()) {
        return Some(lower);
    }
    match lower.as_str() {
        "`" | "grave" | "backtick" => Some("grave".to_owned()),
        "space" => Some("space".to_owned()),
        "minus" | "-" => Some("minus".to_owned()),
        "equal" | "=" => Some("equal".to_owned()),
        "comma" | "," => Some("comma".to_owned()),
        "period" | "." => Some("period".to_owned()),
        "slash" | "/" => Some("slash".to_owned()),
        "semicolon" | ";" => Some("semicolon".to_owned()),
        "apostrophe" | "'" => Some("apostrophe".to_owned()),
        "bracketleft" | "[" => Some("bracketleft".to_owned()),
        "bracketright" | "]" => Some("bracketright".to_owned()),
        "backslash" | "\\" => Some("backslash".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hotkeys_convert_to_xdg_triggers() {
        let defaults = AppConfig::default();
        for action in HOTKEY_ACTIONS {
            let hotkey = crate::state::get_hotkey_field(&defaults, action);
            let trigger = portal_trigger(&hotkey)
                .unwrap_or_else(|| panic!("{action}: no XDG trigger for {hotkey:?}"));
            assert!(!trigger.is_empty(), "{action}: empty XDG trigger");
        }
        assert_eq!(portal_trigger("alt+f11").as_deref(), Some("ALT+F11"));
        assert_eq!(portal_trigger("alt+f").as_deref(), Some("ALT+f"));
        assert_eq!(portal_trigger("alt+`").as_deref(), Some("ALT+grave"));
        assert_eq!(portal_trigger("ctrl+shift+1").as_deref(), Some("CTRL+SHIFT+1"));
        assert_eq!(portal_trigger("alt+mouse4"), None);
    }

    #[test]
    fn portal_app_id_is_valid() {
        PORTAL_APP_ID
            .parse::<AppID>()
            .expect("default portal app id must be valid");
    }

    #[test]
    fn every_action_has_a_description() {
        for action in HOTKEY_ACTIONS {
            assert_ne!(action_description(action), "Genshin Helper action");
        }
    }

    #[test]
    fn managed_desktop_entry_uses_absolute_exec_and_marker() {
        let content = desktop_entry_content(Path::new("/opt/Genshin Helper/GenshinHelper"));
        assert!(content.contains("Exec=\"/opt/Genshin Helper/GenshinHelper\""));
        assert!(content.contains("X-GenshinHelper-Managed=true"));
        assert!(content.starts_with("[Desktop Entry]\n"));
    }
}
