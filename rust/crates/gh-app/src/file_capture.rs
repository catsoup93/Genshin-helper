//! Test-only file capture backend.
//!
//! Decodes a recorded gameplay video through `ffmpeg` into BGR24 frames and
//! serves the latest frame as if it were a live display. This lets the normal
//! tracking loop run without a game, compositor portal, or PipeWire session.

use gh_core::frame::{FrameBuf, PixelFormat, RectI32};
use gh_core::platform::{
    CaptureBackend, GameDisplayInfo, WindowCaptureOutcome, WindowId, WindowInfo, WindowQuery,
};
use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const DEFAULT_FPS: f64 = 30.0;

pub struct FileCaptureBackend {
    width: u32,
    height: u32,
    latest: Arc<Mutex<Option<FrameBuf>>>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl FileCaptureBackend {
    pub fn open(path: &Path) -> Result<Self, String> {
        let (width, height) = probe_dimensions(path)?;
        let fps = std::env::var("GH_CAPTURE_FILE_FPS")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(DEFAULT_FPS);
        let ffmpeg = std::env::var("GH_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned());

        let mut child = Command::new(&ffmpeg)
            .arg("-v")
            .arg("error")
            .arg("-re")
            .arg("-stream_loop")
            .arg("-1")
            .arg("-i")
            .arg(path)
            .arg("-an")
            .arg("-vf")
            .arg(format!("fps={fps}"))
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("bgr24")
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("failed to start {ffmpeg}: {err}"))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ffmpeg did not expose stdout".to_owned())?;
        let latest = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let latest_for_thread = Arc::clone(&latest);
        let stop_for_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("gh-file-capture".to_owned())
            .spawn(move || {
                decode_loop(
                    stdout,
                    width,
                    height,
                    &latest_for_thread,
                    &stop_for_thread,
                );
            })
            .map_err(|err| format!("failed to spawn file decoder: {err}"))?;

        Ok(Self {
            width,
            height,
            latest,
            stop,
            child: Arc::new(Mutex::new(Some(child))),
            thread: Mutex::new(Some(thread)),
        })
    }

    fn crop(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
    ) -> Option<FrameBuf> {
        if left < 0 || top < 0 || width <= 0 || height <= 0 {
            return None;
        }
        let frame = self.latest.lock().ok()?.clone()?;
        let x = left as u32;
        let y = top as u32;
        let w = width as u32;
        let h = height as u32;
        if x.checked_add(w)? > frame.width || y.checked_add(h)? > frame.height {
            return None;
        }
        let src_channels = 3usize;
        let dst_channels = if bgra { 4usize } else { 3usize };
        let src_stride = frame.stride;
        let dst_stride = w as usize * dst_channels;
        let mut data = Vec::with_capacity(dst_stride * h as usize);
        for row in y..y + h {
            let start = row as usize * src_stride + x as usize * src_channels;
            let src = &frame.data[start..start + w as usize * src_channels];
            if bgra {
                for px in src.as_chunks::<3>().0 {
                    data.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            } else {
                data.extend_from_slice(src);
            }
        }
        Some(FrameBuf {
            width: w,
            height: h,
            stride: dst_stride,
            format: if bgra {
                PixelFormat::Bgra8
            } else {
                PixelFormat::Bgr8
            },
            data,
        })
    }
}

impl CaptureBackend for FileCaptureBackend {
    fn capture_region(&self, left: i32, top: i32, width: i32, height: i32) -> Option<FrameBuf> {
        self.crop(left, top, width, height, false)
    }

    fn capture_region_bgra(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        self.crop(left, top, width, height, true)
    }

    fn capture_window_client_outcome(
        &self,
        _window: WindowId,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> WindowCaptureOutcome {
        match self.crop(left, top, width, height, false) {
            Some(frame) => WindowCaptureOutcome::Frame(frame),
            None => WindowCaptureOutcome::Failed,
        }
    }

    fn capture_window_client(
        &self,
        _window: WindowId,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        self.crop(left, top, width, height, false)
    }

    fn window_capture_status(&self) -> String {
        format!("file({}x{})", self.width, self.height)
    }

    fn release_window_capture(&self) {}

    fn close(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for FileCaptureBackend {
    fn drop(&mut self) {
        self.close();
    }
}

pub struct FileWindowQuery {
    width: u32,
    height: u32,
}

impl WindowQuery for FileWindowQuery {
    fn find_game_window(&self, _titles: &[&str], _include_minimized: bool) -> Option<WindowInfo> {
        Some(WindowInfo {
            id: 1,
            rect: RectI32 {
                x: 0,
                y: 0,
                width: self.width as i32,
                height: self.height as i32,
            },
        })
    }

    fn is_window_foreground(&self, _window: WindowId) -> bool {
        true
    }

    fn is_game_visible_unfocused(
        &self,
        _window: WindowId,
        _game_rect: RectI32,
        _hud_windows: &[WindowId],
        _allow_partial: bool,
    ) -> bool {
        true
    }

    fn cursor_screen_pos(&self) -> Option<(i32, i32)> {
        None
    }

    fn monitor_count(&self) -> usize {
        1
    }

    fn game_display_info(&self) -> Option<GameDisplayInfo> {
        Some(GameDisplayInfo {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: self.width as i32,
                height: self.height as i32,
            },
            monitor_rect: None,
            window_rect_logical: None,
            source_is_window: true,
        })
    }
}

pub type FileBackends = (Arc<dyn CaptureBackend>, Arc<dyn WindowQuery>);

pub fn open_file_backends(path: &Path) -> Result<FileBackends, String> {
    let capture = Arc::new(FileCaptureBackend::open(path)?);
    let window_query = Arc::new(FileWindowQuery {
        width: capture.width,
        height: capture.height,
    });
    Ok((capture, window_query))
}

fn probe_dimensions(path: &Path) -> Result<(u32, u32), String> {
    let ffprobe = std::env::var("GH_FFPROBE").unwrap_or_else(|_| "ffprobe".to_owned());
    let output = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(path)
        .output()
        .map_err(|err| format!("failed to start {ffprobe}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "{ffprobe} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.trim().split('x');
    let width = parts
        .next()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("invalid ffprobe width: {text:?}"))?;
    let height = parts
        .next()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("invalid ffprobe height: {text:?}"))?;
    Ok((width, height))
}

fn decode_loop(
    mut stdout: ChildStdout,
    width: u32,
    height: u32,
    latest: &Arc<Mutex<Option<FrameBuf>>>,
    stop: &Arc<AtomicBool>,
) {
    let stride = width as usize * 3;
    let frame_len = stride * height as usize;
    let mut buf = vec![0u8; frame_len];
    while !stop.load(Ordering::Acquire) {
        match stdout.read_exact(&mut buf) {
            Ok(()) => {
                let frame = FrameBuf {
                    width,
                    height,
                    stride,
                    format: PixelFormat::Bgr8,
                    data: buf.clone(),
                };
                if let Ok(mut guard) = latest.lock() {
                    *guard = Some(frame);
                }
            }
            Err(_) => break,
        }
    }
}
