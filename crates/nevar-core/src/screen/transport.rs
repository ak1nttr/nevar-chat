//! Moving video frames between people: one QUIC stream per frame (see [`super::wire`]).
//!
//! The sharer's upload is the bottleneck (no server: every viewer gets their own copy), so
//! [`Fanout`] watches each viewer's queue. A viewer who falls behind skips frames until the
//! next keyframe instead of piling up delay, and the bitrate comes down until frames flow
//! again, then slowly climbs back.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{EndpointId, endpoint::Connection};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::debug;

use super::wire::{HEADER_LEN, MAX_FRAME, VideoFrame};
use crate::node::{Route, current_path};

/// Frames waiting for one viewer. More means their path can't keep up.
const QUEUE: usize = 3;
/// The most a relayed path is asked to carry: public relays are shared and slow.
const RELAY_CAP: u32 = 3_000_000;
/// After falling behind, the bitrate goes down to this share of what was flowing.
const BACK_OFF: f64 = 0.7;
/// Without trouble for this long, the cap is raised...
const CALM: Duration = Duration::from_secs(8);
/// ...by this much...
const RAISE: f64 = 1.2;
/// ...until it's above anything we'd send anyway, and is lifted.
const NO_CAP_ABOVE: u32 = 20_000_000;
const MIN_CAP: u32 = 500_000;

/// What the sharer should do for the viewers' sake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A viewer needs a picture that decodes on its own.
    Keyframe,
    /// Keep the bitrate at most this (bits per second), or lift the limit.
    Cap(Option<u32>),
}

struct Viewer {
    tx: mpsc::Sender<Arc<VideoFrame>>,
    /// Waiting for a keyframe after frames were dropped.
    skipping: Arc<AtomicBool>,
    conn: Connection,
    _task: AbortOnDrop,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Rate {
    cap: Option<u32>,
    /// Bytes handed out since `since`, to know what was flowing.
    bytes: u64,
    since: Instant,
    last_trouble: Instant,
    /// The cap the sharer was last told.
    told: Option<Option<u32>>,
}

/// Sends our screen to everyone watching it.
pub struct Fanout {
    viewers: Mutex<HashMap<EndpointId, Viewer>>,
    rate: Mutex<Rate>,
    rt: tokio::runtime::Handle,
    signal: Box<dyn Fn(Signal) + Send + Sync>,
}

impl Fanout {
    pub fn new(rt: tokio::runtime::Handle, signal: impl Fn(Signal) + Send + Sync + 'static) -> Self {
        let now = Instant::now();
        Self {
            viewers: Mutex::default(),
            rate: Mutex::new(Rate { cap: None, bytes: 0, since: now, last_trouble: now, told: None }),
            rt,
            signal: Box::new(signal),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.viewers.lock().unwrap().is_empty()
    }

    pub fn viewers(&self) -> Vec<EndpointId> {
        self.viewers.lock().unwrap().keys().copied().collect()
    }

    /// Starts sending to `id` over `conn`, beginning with a keyframe.
    pub fn add(&self, id: EndpointId, conn: Connection) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let skipping = Arc::new(AtomicBool::new(true));
        let task = AbortOnDrop(self.rt.spawn(send_loop(id, conn.clone(), rx)));
        self.viewers.lock().unwrap().insert(id, Viewer { tx, skipping, conn, _task: task });
        (self.signal)(Signal::Keyframe);
        self.update_cap(false);
    }

    pub fn remove(&self, id: &EndpointId) {
        if self.viewers.lock().unwrap().remove(id).is_some() {
            self.update_cap(false);
        }
    }

    /// Hands a frame to every viewer. Called on the sharing thread.
    pub fn send(&self, frame: VideoFrame) {
        let frame = Arc::new(frame);
        let mut behind = false;
        for viewer in self.viewers.lock().unwrap().values() {
            if viewer.skipping.load(Ordering::Relaxed) {
                if !frame.key {
                    continue;
                }
                viewer.skipping.store(false, Ordering::Relaxed);
            }
            if viewer.tx.try_send(frame.clone()).is_err() {
                // Their path is full: drop until a keyframe, which we ask for right away.
                viewer.skipping.store(true, Ordering::Relaxed);
                behind = true;
            }
        }
        self.rate.lock().unwrap().bytes += (frame.data.len() + HEADER_LEN) as u64;
        if behind {
            (self.signal)(Signal::Keyframe);
        }
        self.update_cap(behind);
    }

    /// Adjusts the bitrate cap: down after trouble, up after a calm while, never above
    /// what a relayed viewer's path takes.
    fn update_cap(&self, trouble: bool) {
        let relayed = self.viewers.lock().unwrap().values().any(|v| current_path(&v.conn).0 == Route::Relayed);
        let mut rate = self.rate.lock().unwrap();
        let now = Instant::now();
        let elapsed = now.duration_since(rate.since);
        let flowing = (rate.bytes as f64 * 8.0 / elapsed.as_secs_f64().max(0.5)) as u32;
        if elapsed > Duration::from_secs(2) {
            rate.bytes = 0;
            rate.since = now;
        }
        let mut cap = rate.cap;
        if trouble {
            cap = Some(((flowing as f64 * BACK_OFF) as u32).max(MIN_CAP));
            rate.last_trouble = now;
        } else if let Some(c) = cap
            && now.duration_since(rate.last_trouble) > CALM
        {
            let raised = (c as f64 * RAISE) as u32;
            cap = (raised < NO_CAP_ABOVE).then_some(raised);
            rate.last_trouble = now; // Next step after another calm while.
        }
        rate.cap = cap;
        let effective = if relayed { Some(cap.unwrap_or(RELAY_CAP).min(RELAY_CAP)) } else { cap };
        if rate.told == Some(effective) {
            return;
        }
        rate.told = Some(effective);
        drop(rate);
        (self.signal)(Signal::Cap(effective));
    }
}

async fn send_loop(id: EndpointId, conn: Connection, mut frames: mpsc::Receiver<Arc<VideoFrame>>) {
    while let Some(frame) = frames.recv().await {
        let sent = async {
            let mut stream = conn.open_uni().await?;
            stream.write_all(&frame.header()).await?;
            stream.write_all(&frame.data).await?;
            stream.finish()?;
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = sent {
            debug!(viewer = %id.fmt_short(), "video send stopped: {e:#}");
            return;
        }
    }
}

/// Reads frames others send us on `conn` until it closes.
pub async fn receive(conn: Connection, on_frame: impl Fn(VideoFrame)) {
    // Streams are accepted in the order they were opened, which is the frames' order: read
    // them one by one and the picture never goes back in time.
    while let Ok(mut stream) = conn.accept_uni().await {
        match stream.read_to_end(MAX_FRAME).await {
            Ok(bytes) => match VideoFrame::parse(&bytes) {
                Ok(frame) => on_frame(frame),
                Err(e) => debug!("bad video frame: {e:#}"),
            },
            Err(e) => debug!("video frame lost: {e:#}"),
        }
    }
}

/// Puts a viewer's incoming frames in order: a frame that's missing means the picture
/// can't be decoded until the next keyframe, so skip to it and ask for one.
#[derive(Debug, Default)]
pub struct Reassembly {
    next: Option<u32>,
    waiting_for_key: bool,
    last_ask: Option<Instant>,
}

/// What to do with an arriving frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Arrival {
    Show,
    /// Drop it; `true`: ask the sharer for a keyframe now.
    Skip(bool),
}

impl Reassembly {
    pub fn arrive(&mut self, frame: &VideoFrame, now: Instant) -> Arrival {
        // A frame older than one already shown is useless (shouldn't happen: see `receive`).
        if let Some(next) = self.next
            && (frame.seq.wrapping_sub(next) as i32) < 0
        {
            return Arrival::Skip(false);
        }
        let in_order = self.next.is_none_or(|n| n == frame.seq);
        if frame.key {
            self.waiting_for_key = false;
        } else if !in_order || self.next.is_none() {
            self.waiting_for_key = true;
        }
        if self.waiting_for_key {
            let ask = self.last_ask.is_none_or(|t| now.duration_since(t) > Duration::from_millis(500));
            if ask {
                self.last_ask = Some(now);
            }
            return Arrival::Skip(ask);
        }
        self.next = Some(frame.seq.wrapping_add(1));
        Arrival::Show
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u32, key: bool) -> VideoFrame {
        VideoFrame { seq, key, at_us: 0, width: 2, height: 2, data: vec![] }
    }

    #[test]
    fn skips_to_the_next_keyframe_after_a_gap() {
        let mut r = Reassembly::default();
        let t = Instant::now();
        assert_eq!(r.arrive(&frame(5, false), t), Arrival::Skip(true), "can't start mid-stream");
        assert_eq!(r.arrive(&frame(6, false), t), Arrival::Skip(false), "asked just now");
        assert_eq!(r.arrive(&frame(7, true), t), Arrival::Show);
        assert_eq!(r.arrive(&frame(8, false), t), Arrival::Show);
        // Frame 9 lost, a second later.
        let t = t + Duration::from_secs(1);
        assert_eq!(r.arrive(&frame(10, false), t), Arrival::Skip(true));
        assert_eq!(r.arrive(&frame(11, true), t), Arrival::Show);
        assert_eq!(r.arrive(&frame(12, false), t), Arrival::Show);
        assert_eq!(r.arrive(&frame(11, false), t), Arrival::Skip(false), "older than shown");
    }
}
