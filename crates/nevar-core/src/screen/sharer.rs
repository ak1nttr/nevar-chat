//! The sharing pipeline, on its own thread: capture → scale/convert (GPU) → encode (GPU) →
//! hand frames out. Nothing is encoded while nobody watches, and nothing at all while the
//! picture stands still, so sharing a quiet screen costs almost nothing.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{
    capture::{Capture, Frame},
    encoder::{self, Encoder},
    gpu::{Converter, Gpu, fit},
    sources::Source,
    wire::VideoFrame,
};

/// How the picture is sent. Changeable while sharing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Quality {
    /// At most this tall; 0 keeps the original size. Never made larger.
    pub max_height: u32,
    pub fps: u32,
    /// Kilobits per second; 0 picks one from the size and frame rate.
    pub bitrate_kbps: u32,
    /// Show the mouse pointer.
    pub cursor: bool,
}

impl Default for Quality {
    fn default() -> Self {
        Self { max_height: 1080, fps: 30, bitrate_kbps: 0, cursor: true }
    }
}

/// Bits per second for a picture: enough for sharp text and smooth motion, within 1–16 Mbps.
pub fn auto_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let bits = width as f64 * height as f64 * fps.clamp(5, 60) as f64 * 0.07;
    (bits as u32).clamp(1_000_000, 16_000_000)
}

enum Command {
    Quality(Quality),
    Watched(bool),
    Keyframe,
    /// The most the network takes, in bits per second (`None`: no limit).
    Cap(Option<u32>),
}

/// Why sharing stopped by itself.
pub enum Ended {
    /// The window was closed or the screen unplugged.
    SourceGone,
    Failed(String),
}

/// Shares one screen or window until dropped.
pub struct Sharer {
    control: ShareControl,
    stop: Arc<AtomicBool>,
}

impl Drop for Sharer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Steers a running [`Sharer`] from anywhere; doesn't keep it running.
#[derive(Clone)]
pub struct ShareControl {
    commands: Sender<Command>,
}

impl Sharer {
    /// Starts capturing. `on_frame` gets each encoded frame (only while someone watches);
    /// `on_end` is called if sharing stops by itself.
    pub fn start(
        source: &Source,
        quality: Quality,
        on_frame: impl FnMut(VideoFrame) + Send + 'static,
        on_end: impl FnOnce(Ended) + Send + 'static,
    ) -> Result<Self> {
        let (kind, handle) = source.handle().context("not a screen or window")?;
        let (commands, inbox) = channel();
        let (ready_tx, ready) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let name = source.name.clone();
        std::thread::Builder::new().name("screen-share".into()).spawn(move || {
            // SAFETY: COM for this thread, as WinRT capture and Media Foundation need.
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
            };
            let setup = Gpu::new().and_then(|gpu| Ok((Capture::start(&gpu, kind, handle, quality.cursor)?, gpu)));
            let (capture, gpu) = match setup {
                Ok(ok) => {
                    let _ = ready_tx.send(Ok(()));
                    ok
                }
                Err(e) => return drop(ready_tx.send(Err(e))),
            };
            info!(source = %name, "screen sharing started");
            let mut pipeline = Pipeline::new(gpu, capture, quality);
            let end = pipeline.run(&inbox, &stopped, on_frame);
            info!(source = %name, "screen sharing stopped");
            if let Some(end) = end {
                on_end(end);
            }
        })?;
        ready.recv_timeout(Duration::from_secs(5)).context("the capture didn't start")??;
        Ok(Self { control: ShareControl { commands }, stop })
    }

    pub fn control(&self) -> ShareControl {
        self.control.clone()
    }
}

impl ShareControl {
    pub fn set_quality(&self, quality: Quality) {
        let _ = self.commands.send(Command::Quality(quality));
    }

    /// Someone is watching (encode), or nobody is (don't).
    pub fn set_watched(&self, watched: bool) {
        let _ = self.commands.send(Command::Watched(watched));
    }

    /// A viewer joined or lost frames: send a picture decodable on its own.
    pub fn keyframe(&self) {
        let _ = self.commands.send(Command::Keyframe);
    }

    /// Keeps the bitrate under what the slowest viewer's path carries.
    pub fn set_cap(&self, bits_per_second: Option<u32>) {
        let _ = self.commands.send(Command::Cap(bits_per_second));
    }
}

struct Pipeline {
    gpu: Gpu,
    capture: Capture,
    quality: Quality,
    watched: bool,
    cap: Option<u32>,
    /// The newest picture, kept so a viewer who arrives while nothing moves still gets one.
    latest: Option<Frame>,
    /// Converter and encoder, made when someone watches; their output size.
    coder: Option<(Converter, Encoder)>,
    want_key: bool,
    seq: u32,
    started: Instant,
}

impl Pipeline {
    fn new(gpu: Gpu, capture: Capture, quality: Quality) -> Self {
        Self {
            gpu,
            capture,
            quality,
            watched: false,
            cap: None,
            latest: None,
            coder: None,
            want_key: true,
            seq: 0,
            started: Instant::now(),
        }
    }

    fn run(&mut self, inbox: &Receiver<Command>, stop: &AtomicBool, mut on_frame: impl FnMut(VideoFrame)) -> Option<Ended> {
        let mut due = Instant::now();
        loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            loop {
                match inbox.try_recv() {
                    Ok(command) => self.apply(command),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return None,
                }
            }
            if self.capture.closed() {
                return Some(Ended::SourceGone);
            }
            if let Err(e) = self.step(&mut on_frame) {
                warn!("screen sharing failed: {e:#}");
                return Some(Ended::Failed(format!("{e:#}")));
            }
            let tick = Duration::from_secs(1) / self.quality.fps.clamp(1, 60);
            due += tick;
            let now = Instant::now();
            if due < now {
                due = now; // Fell behind (a slow encoder): don't try to catch up.
            }
            std::thread::sleep(due - now);
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Quality(q) => {
                if q.cursor != self.quality.cursor {
                    self.capture.set_cursor(q.cursor);
                }
                self.quality = q;
                self.update_bitrate();
            }
            Command::Watched(on) => {
                self.watched = on;
                self.want_key = true;
                if !on {
                    self.coder = None; // Frees the encoder session on the graphics card.
                }
            }
            Command::Keyframe => self.want_key = true,
            Command::Cap(cap) => {
                self.cap = cap;
                self.update_bitrate();
            }
        }
    }

    fn bitrate(&self, width: u32, height: u32) -> u32 {
        let chosen = match self.quality.bitrate_kbps {
            0 => auto_bitrate(width, height, self.quality.fps),
            kbps => kbps.saturating_mul(1000),
        };
        self.cap.map_or(chosen, |cap| chosen.min(cap)).max(300_000)
    }

    fn update_bitrate(&mut self) {
        let Some((w, h)) = self.coder.as_ref().map(|(_, e)| (e.settings.width, e.settings.height)) else { return };
        let bitrate = self.bitrate(w, h);
        if let Some((_, encoder)) = &mut self.coder
            && bitrate != encoder.settings.bitrate
        {
            encoder.set_bitrate(bitrate);
        }
    }

    fn step(&mut self, on_frame: &mut impl FnMut(VideoFrame)) -> Result<()> {
        let fresh = self.capture.next()?;
        let changed = fresh.is_some();
        if let Some(frame) = fresh {
            self.latest = Some(frame);
        }
        if !self.watched {
            return Ok(());
        }
        let Some(frame) = &self.latest else { return Ok(()) };
        let size = frame.size;
        let out = fit(size.0, size.1, self.quality.max_height);

        let stale = self.coder.as_ref().is_none_or(|(c, e)| {
            c.in_size != size || c.out_size != out || e.settings.fps != self.quality.fps.clamp(1, 60)
        });
        if stale {
            let settings = encoder::Settings {
                width: out.0,
                height: out.1,
                fps: self.quality.fps.clamp(1, 60),
                bitrate: self.bitrate(out.0, out.1),
            };
            // The old encoder goes first: consumer cards allow only a few at once.
            self.coder = None;
            self.coder = Some((Converter::new(&self.gpu, size, out)?, Encoder::new(&self.gpu, settings)?));
            self.want_key = true;
        }
        let (converter, encoder) = self.coder.as_mut().expect("made above");

        let at_us = self.started.elapsed().as_micros() as u64;
        let encoded = if changed || self.want_key {
            let nv12 = converter.convert(&frame.texture)?;
            let key = self.want_key;
            let encoded = encoder.encode(&nv12, at_us, key)?;
            // A busy encoder skips the frame: then the keyframe is still owed.
            self.want_key = key && !encoder.accepted;
            encoded
        } else {
            encoder.poll()?
        };
        let (width, height) = (out.0 as u16, out.1 as u16);
        for e in encoded {
            self.seq = self.seq.wrapping_add(1);
            on_frame(VideoFrame { seq: self.seq, key: e.key, at_us: e.at_us, width, height, data: e.data });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_follows_the_picture() {
        assert_eq!(auto_bitrate(1920, 1080, 30), 4_354_560);
        assert_eq!(auto_bitrate(1920, 1080, 60), 8_709_120);
        assert_eq!(auto_bitrate(640, 360, 15), 1_000_000);
        assert_eq!(auto_bitrate(3840, 2160, 60), 16_000_000);
    }
}

/// Shares a small window of its own, placed off screen, end to end.
/// `cargo test -p nevar-core --lib shares_a_window -- --ignored --nocapture`
#[cfg(test)]
mod window_test {
    use std::sync::{Arc, Mutex};

    use windows::{
        Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, ShowWindow, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        },
        core::w,
    };

    use super::*;
    use crate::screen::{
        encoder::nal_types,
        sources::{SourceKind, source_id},
    };

    #[test]
    #[ignore = "opens a window (off screen) and uses the graphics card"]
    fn shares_a_window() {
        // SAFETY: a plain static-text window, destroyed at the end.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("nevar ekran testi"),
                WS_POPUP | WS_VISIBLE,
                -3000,
                -3000,
                640,
                360,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        unsafe {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            let _ = windows::Win32::Graphics::Gdi::UpdateWindow(window);
        }
        let source = Source {
            id: source_id(SourceKind::Window, window.0 as isize),
            kind: SourceKind::Window,
            name: "test".into(),
            app: None,
            pid: None,
            width: 640,
            height: 360,
            primary: false,
        };
        let frames = Arc::new(Mutex::new(Vec::<VideoFrame>::new()));
        let sink = frames.clone();
        let sharer = Sharer::start(&source, Quality::default(), move |f| sink.lock().unwrap().push(f), |_| {}).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(frames.lock().unwrap().is_empty(), "nothing is encoded while nobody watches");
        sharer.control().set_watched(true);
        std::thread::sleep(Duration::from_millis(800));
        sharer.control().keyframe();
        std::thread::sleep(Duration::from_millis(300));
        drop(sharer);
        unsafe {
            let _ = DestroyWindow(window);
        }
        let frames = frames.lock().unwrap();
        eprintln!("{} frames: {:?}", frames.len(), frames.iter().map(|f| (f.key, f.width, f.height, f.data.len())).collect::<Vec<_>>());
        assert!(frames.len() >= 2, "a picture when watching starts, another on request (the window stands still)");
        assert!(frames[0].key && nal_types(&frames[0].data).any(|t| t == 7));
        // Display scaling makes the window larger in pixels; its shape stays.
        let (w, h) = (frames[0].width as u32, frames[0].height as u32);
        assert!(w >= 640 && w * 9 == h * 16, "{w}x{h}");
    }
}
