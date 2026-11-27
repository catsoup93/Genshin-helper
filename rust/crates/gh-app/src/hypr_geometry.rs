//! Passive Hyprland window/monitor geometry polling for Linux overlay placement.
//!
//! Only read-only queries are issued (`hyprctl -j clients` and
//! `hyprctl -j monitors`). No dispatch, keyword, focus, or input commands are
//! sent. Polling is deliberately low-rate and is forced on window attach/loss.

use gh_core::frame::RectI32;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const FORCE_CHECK: Duration = Duration::from_millis(100);
/// Exact classes used by Genshin under Wine/Proton. `genshinimpact.exe` is the
/// game itself; `steam_proton` is the Proton wrapper class. Generic Steam
/// classes such as `steam_app_*` are deliberately not accepted: they match
/// unrelated games.
const GAME_CLASSES: [&str; 2] = ["steam_proton", "genshinimpact.exe"];
static QUERY_WARNING: Once = Once::new();
static STREAM_SIZE_WARNING: Once = Once::new();

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CompositorGeometry {
    pub window_rect: RectI32,
    pub monitor_rect: RectI32,
    /// Monitor scale factor used to convert Hyprland's logical coordinates
    /// back to physical pixels.
    pub scale: f64,
    /// True/False when Hyprland's client focus history identifies the matched
    /// game window as focused. `None` when the compositor does not expose it.
    pub game_focused: Option<bool>,
}

/// Warns once when the selected PipeWire window does not match the geometry of
/// the game window found by Hyprland. This is diagnostic only: the capture
/// stream and tracking behavior are left unchanged.
pub(crate) fn warn_stream_size_mismatch(geometry: CompositorGeometry, stream: RectI32) {
    let scale = geometry.scale.max(0.1);
    let expected_w = (geometry.window_rect.width as f64 * scale).round() as i32;
    let expected_h = (geometry.window_rect.height as f64 * scale).round() as i32;
    if expected_w <= 0 || expected_h <= 0 {
        return;
    }
    if (expected_w - stream.width).abs() <= 2 && (expected_h - stream.height).abs() <= 2 {
        return;
    }
    STREAM_SIZE_WARNING.call_once(|| {
        tracing::warn!(
            target: "gh_app::geometry",
            "[Geometry] Hyprland game window is {expected_w}x{expected_h} but the PipeWire capture stream is {}x{}; the capture source looks like the wrong window. Tracking continues unchanged.",
            stream.width,
            stream.height
        );
    });
}

pub(crate) struct GeometryCache {
    enabled: bool,
    latest: Mutex<Option<CompositorGeometry>>,
    force: AtomicBool,
}

impl GeometryCache {
    pub(crate) fn start() -> Arc<Self> {
        let enabled = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some();
        let cache = Arc::new(Self {
            enabled,
            latest: Mutex::new(None),
            force: AtomicBool::new(true),
        });
        if enabled {
            let cache_for_thread = Arc::clone(&cache);
            let _ = std::thread::Builder::new()
                .name("gh-hypr-geometry".to_owned())
                .spawn(move || poll_loop(cache_for_thread));
        }
        cache
    }

    pub(crate) fn latest(&self) -> Option<CompositorGeometry> {
        if !self.enabled {
            return None;
        }
        self.latest
            .lock()
            .ok()
            .and_then(|guard| *guard)
    }

    pub(crate) fn force_refresh(&self) {
        if self.enabled {
            self.force.store(true, Ordering::Release);
        }
    }
}

fn poll_loop(cache: Arc<GeometryCache>) {
    let mut last_poll = Instant::now() - POLL_INTERVAL;
    loop {
        let force = cache.force.swap(false, Ordering::AcqRel);
        if force || last_poll.elapsed() >= POLL_INTERVAL {
            let result = query_hyprland();
            let latest = match result {
                Ok(geometry) => geometry,
                Err(err) => {
                    QUERY_WARNING.call_once(|| {
                        tracing::warn!(
                            target: "gh_app::geometry",
                            "[Geometry] Hyprland window geometry unavailable ({err}); using capture/fullscreen fallback"
                        );
                    });
                    None
                }
            };
            if let Ok(mut guard) = cache.latest.lock() {
                *guard = latest;
            }
            last_poll = Instant::now();
        }
        std::thread::sleep(FORCE_CHECK);
    }
}

fn query_hyprland() -> Result<Option<CompositorGeometry>, String> {
    let clients = run_hyprctl("clients")?;
    let monitors = run_hyprctl("monitors")?;
    Ok(parse_geometry(&clients, &monitors, &crate::state::WINDOW_TITLES))
}

fn run_hyprctl(query: &str) -> Result<String, String> {
    let output = std::process::Command::new("hyprctl")
        .args(["-j", query])
        .output()
        .map_err(|err| format!("hyprctl {query}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "hyprctl {query} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|err| format!("hyprctl {query} utf8: {err}"))
}

/// Matches only a Genshin game window. Both the class and the title must match
/// exactly (case-insensitive, whitespace-trimmed); substring heuristics are
/// forbidden because browser tabs and terminals can contain "genshin".
fn is_game_window(title: &str, class: &str, titles: &[&str]) -> bool {
    let class_ok = GAME_CLASSES
        .iter()
        .any(|candidate| class.trim().eq_ignore_ascii_case(candidate));
    if !class_ok {
        return false;
    }
    let title = title.trim();
    titles
        .iter()
        .any(|candidate| title.eq_ignore_ascii_case(candidate.trim()))
}

fn parse_geometry(
    clients_json: &str,
    monitors_json: &str,
    titles: &[&str],
) -> Option<CompositorGeometry> {
    let clients: Value = serde_json::from_str(clients_json).ok()?;
    let monitors: Value = serde_json::from_str(monitors_json).ok()?;
    let clients = clients.as_array()?;
    let monitors = monitors.as_array()?;

    let mut matched = None;
    for client in clients {
        if !client
            .get("mapped")
            .and_then(Value::as_bool)
            .unwrap_or(true)
            || client
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            continue;
        }
        let title = client
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let class = client
            .get("class")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !is_game_window(title, class, titles) {
            continue;
        }
        let Some((x, y)) = pair(client.get("at")) else {
            continue;
        };
        let Some((width, height)) = pair(client.get("size")) else {
            continue;
        };
        if width <= 0 || height <= 0 {
            continue;
        }
        let Some(monitor_id) = client.get("monitor").and_then(Value::as_u64) else {
            continue;
        };
        let fullscreen = client
            .get("fullscreen")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let game_focused = client
            .get("focusHistoryID")
            .and_then(Value::as_i64)
            .map(|focus| focus == 0);
        matched = Some((
            RectI32 { x, y, width, height },
            monitor_id,
            fullscreen,
            game_focused,
        ));
        break;
    }

    let (mut window_rect, monitor_id, fullscreen, game_focused) = matched?;
    let monitor = monitors
        .iter()
        .find(|monitor| monitor.get("id").and_then(Value::as_u64) == Some(monitor_id))?;
    let x = monitor.get("x").and_then(Value::as_i64)? as i32;
    let y = monitor.get("y").and_then(Value::as_i64)? as i32;
    let width = monitor.get("width").and_then(Value::as_i64)? as f64;
    let height = monitor.get("height").and_then(Value::as_i64)? as f64;
    let scale = monitor
        .get("scale")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .max(0.1);
    let logical_width = (width / scale).round().max(1.0) as i32;
    let logical_height = (height / scale).round().max(1.0) as i32;
    let monitor_rect = RectI32 {
        x,
        y,
        width: logical_width,
        height: logical_height,
    };
    if fullscreen != 0 {
        window_rect = monitor_rect;
    }
    Some(CompositorGeometry {
        window_rect,
        monitor_rect,
        scale,
        game_focused,
    })
}

fn pair(value: Option<&Value>) -> Option<(i32, i32)> {
    let array = value?.as_array()?;
    if array.len() < 2 {
        return None;
    }
    Some((
        i32::try_from(array[0].as_i64()?).ok()?,
        i32::try_from(array[1].as_i64()?).ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITORS: &str = r#"[
        {"id":0,"name":"DP-1","x":5000,"y":2030,"width":3840,"height":2160,"scale":1.5},
        {"id":1,"name":"DP-2","x":7560,"y":2030,"width":1920,"height":1080,"scale":1.0},
        {"id":2,"name":"DP-3","x":0,"y":0,"width":3840,"height":2160,"scale":1.0}
    ]"#;

    #[test]
    fn parses_window_and_monitor_in_logical_space() {
        let clients = r#"[{
            "mapped":true,"hidden":false,"at":[5100,2100],"size":[2560,1440],
            "monitor":0,"class":"genshinimpact.exe","title":"Genshin Impact","fullscreen":0
        }]"#;
        let geometry = parse_geometry(clients, MONITORS, &["Genshin Impact", "原神"])
            .expect("geometry");
        assert_eq!(
            geometry.monitor_rect,
            RectI32 {
                x: 5000,
                y: 2030,
                width: 2560,
                height: 1440
            }
        );
        assert_eq!(
            geometry.window_rect,
            RectI32 {
                x: 5100,
                y: 2100,
                width: 2560,
                height: 1440
            }
        );
    }

    #[test]
    fn fullscreen_window_uses_monitor_rect() {
        let clients = r#"[{
            "mapped":true,"at":[7560,2030],"size":[1920,1080],
            "monitor":1,"class":"genshinimpact.exe","title":"Genshin Impact","fullscreen":2
        }]"#;
        let geometry = parse_geometry(clients, MONITORS, &["Genshin Impact"])
            .expect("fullscreen");
        assert_eq!(geometry.window_rect, geometry.monitor_rect);
        assert_eq!(geometry.monitor_rect.width, 1920);
    }

    #[test]
    fn steam_proton_fullscreen_matches_4k_monitor() {
        let clients = r#"[{
            "mapped":true,"at":[0,0],"size":[3840,2160],
            "monitor":2,"class":"steam_proton","title":"Genshin Impact","fullscreen":2,
            "focusHistoryID":0
        }]"#;
        let geometry = parse_geometry(clients, MONITORS, &["Genshin Impact"])
            .expect("steam_proton fullscreen");
        assert_eq!(
            geometry.window_rect,
            RectI32 {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160
            }
        );
        assert_eq!(geometry.window_rect, geometry.monitor_rect);
        assert_eq!(geometry.scale, 1.0);
        assert_eq!(geometry.game_focused, Some(true));
    }

    #[test]
    fn ignores_browser_and_terminal_then_matches_game() {
        let clients = r#"[
            {
                "mapped":true,"hidden":false,"at":[5063,2119],"size":[1844,2018],
                "monitor":2,"class":"firefox",
                "title":"Running Genshin-helper on Linux - Claude — Mozilla Firefox",
                "fullscreen":0
            },
            {
                "mapped":true,"hidden":false,"at":[20,20],"size":[800,600],
                "monitor":2,"class":"kitty","title":"Genshin Impact","fullscreen":0
            },
            {
                "mapped":true,"hidden":false,"at":[0,0],"size":[3840,2160],
                "monitor":2,"class":"steam_proton","title":"Genshin Impact","fullscreen":2,
                "focusHistoryID":1
            }
        ]"#;
        let geometry = parse_geometry(clients, MONITORS, &["Genshin Impact", "原神"])
            .expect("game window after ignored browser/terminal");
        assert_eq!(geometry.window_rect.width, 3840);
        assert_eq!(geometry.window_rect.height, 2160);
        assert_eq!(geometry.game_focused, Some(false));
    }

    #[test]
    fn rejects_generic_steam_classes_and_title_suffixes() {
        let steam_app = r#"[{
            "mapped":true,"at":[0,0],"size":[1920,1080],
            "monitor":2,"class":"steam_app_2358720","title":"Genshin Impact","fullscreen":0
        }]"#;
        assert!(parse_geometry(steam_app, MONITORS, &["Genshin Impact"]).is_none());

        let title_suffix = r#"[{
            "mapped":true,"at":[0,0],"size":[1920,1080],
            "monitor":2,"class":"steam_proton","title":"Genshin Impact - YouTube","fullscreen":0
        }]"#;
        assert!(parse_geometry(title_suffix, MONITORS, &["Genshin Impact"]).is_none());
    }

    #[test]
    fn unrelated_window_and_bad_json_fall_back() {
        let clients = r#"[{
            "mapped":true,"at":[10,20],"size":[800,600],
            "monitor":0,"class":"kitty","title":"terminal","fullscreen":0
        }]"#;
        assert!(parse_geometry(clients, MONITORS, &["Genshin Impact"]).is_none());
        assert!(parse_geometry("{broken", MONITORS, &["Genshin Impact"]).is_none());
    }
}
