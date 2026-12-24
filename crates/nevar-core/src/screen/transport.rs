//! Moving video frames between people: one QUIC stream per frame (see [`super::wire`]).
//!
//! The sharer's upload is the bottleneck (no server: every viewer gets their own copy). QUIC
//! takes megabytes off our hands long before they reach anyone, so a frame being "sent" says
//! nothing: what counts is when it's acknowledged. A viewer whose frames take too long has the
//! late ones thrown away and continues from a fresh keyframe, instead of piling up delay, and
//! the bitrate comes down to what their path carried, then climbs back.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{Connection, SendStream},
};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::{debug, info};

use super::wire::{HEADER_LEN, MAX_FRAME, VideoFrame};
use crate::node::{Route, current_path};

/// Frames waiting to be handed to one viewer's connection.
const QUEUE: usize = 3;
/// A frame not acknowledged this long (plus a round trip) after sending is late.
const LATE: Duration = Duration::from_millis(500);
/// Ask for a keyframe at most this often.
const ASK_EVERY: Duration = Duration::from_millis(500);
/// The most a relayed path is asked to carry: public relays are shared and slow.
const RELAY_CAP: u32 = 3_000_000;
/// After falling behind, the bitrate goes down to this share of what the path carried...
const BACK_OFF: f64 = 0.7;
/// ...but by no more than half at once: a short hiccup says little about the path.
const MOST_DROP: f64 = 0.5;
/// And by at least this much, or it would just happen again.
const LEAST_DROP: f64 = 0.85;
/// Without trouble for this long, the cap is raised...
const CALM: Duration = Duration::from_secs(4);
/// ...by this much...
const RAISE: f64 = 1.25;
/// ...but where it went wrong before, wait this long before trying again.
const HOLD: Duration = Duration::from_secs(30);
/// Above anything we'd send anyway: the cap is lifted.
const NO_CAP_ABOVE: u32 = 20_000_000;
const MIN_CAP: u32 = 300_000;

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
    state: Arc<ViewerState>,
    conn: Connection,
    _task: AbortOnDrop,
}

struct ViewerState {
    /// Frames were dropped: nothing decodes until the next keyframe.
    skipping: AtomicBool,
    /// Their path is clogged: nothing new until it's clear.
    clogged: AtomicBool,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The bitrate limit, following what the viewers' paths carry.
#[derive(Debug)]
struct Rate {
    cap: Option<u32>,
    /// Bitrate at which it last went wrong.
    ceiling: Option<u32>,
    last_change: Instant,
}

impl Rate {
    fn new(now: Instant) -> Self {
        Self { cap: None, ceiling: None, last_change: now }
    }

    /// Frames were late while sending `sending` bits per second, of which `carried` got out.
    fn trouble(&mut self, sending: u32, carried: u32, now: Instant) {
        let sending = sending as f64;
        let next = (carried as f64 * BACK_OFF).clamp(sending * MOST_DROP, sending * LEAST_DROP);
        self.ceiling = Some(sending as u32);
        self.cap = Some((next as u32).max(MIN_CAP));
        self.last_change = now;
    }

    /// Raises the cap after a calm while.
    fn calm(&mut self, now: Instant) {
        let Some(cap) = self.cap else { return };
        let raised = (cap as f64 * RAISE) as u32;
        let wait = if self.ceiling.is_some_and(|c| raised >= c) { HOLD } else { CALM };
        if now.duration_since(self.last_change) >= wait {
            self.cap = (raised < NO_CAP_ABOVE).then_some(raised);
            self.last_change = now;
        }
    }
}

struct Limits {
    rate: Rate,
    /// Bytes sent since `since`, to know what was flowing.
    bytes: u64,
    since: Instant,
    /// Bits per second over the last full stretch.
    flowing: u32,
    /// The cap the sharer was last told.
    told: Option<Option<u32>>,
    last_ask: Option<Instant>,
}

/// Sends our screen to everyone watching it.
pub struct Fanout {
    inner: Arc<Inner>,
    rt: tokio::runtime::Handle,
}

struct Inner {
    viewers: Mutex<HashMap<EndpointId, Viewer>>,
    limits: Mutex<Limits>,
    signal: Box<dyn Fn(Signal) + Send + Sync>,
}

impl Fanout {
    pub fn new(rt: tokio::runtime::Handle, signal: impl Fn(Signal) + Send + Sync + 'static) -> Self {
        let now = Instant::now();
        let limits = Limits { rate: Rate::new(now), bytes: 0, since: now, flowing: 0, told: None, last_ask: None };
        let inner = Inner { viewers: Mutex::default(), limits: Mutex::new(limits), signal: Box::new(signal) };
        Self { inner: Arc::new(inner), rt }
    }

    pub fn is_empty(&self) -> bool {
        self.inner.viewers.lock().unwrap().is_empty()
    }

    pub fn viewers(&self) -> Vec<EndpointId> {
        self.inner.viewers.lock().unwrap().keys().copied().collect()
    }

    /// Starts sending to `id` over `conn`, beginning with a keyframe. For someone already
    /// watching: just the keyframe.
    pub fn add(&self, id: EndpointId, conn: Connection) {
        {
            let mut viewers = self.inner.viewers.lock().unwrap();
            match viewers.get(&id) {
                Some(v) if v.conn.stable_id() == conn.stable_id() && !v._task.0.is_finished() => {}
                _ => {
                    let (tx, rx) = mpsc::channel(QUEUE);
                    let state = Arc::new(ViewerState { skipping: true.into(), clogged: false.into() });
                    let sending = send_loop(id, conn.clone(), rx, state.clone(), Arc::downgrade(&self.inner));
                    let task = AbortOnDrop(self.rt.spawn(sending));
                    viewers.insert(id, Viewer { tx, state, conn, _task: task });
                }
            }
        }
        (self.inner.signal)(Signal::Keyframe);
        self.inner.update_cap();
    }

    pub fn remove(&self, id: &EndpointId) {
        let gone = self.inner.viewers.lock().unwrap().remove(id);
        if gone.is_some() {
            self.inner.update_cap();
        }
    }

    /// Hands a frame to every viewer. Called on the sharing thread.
    pub fn send(&self, frame: VideoFrame) {
        let frame = Arc::new(frame);
        let mut want_key = false;
        let mut sent = false;
        for viewer in self.inner.viewers.lock().unwrap().values() {
            let state = &viewer.state;
            if state.clogged.load(Ordering::Acquire) {
                continue; // A keyframe is asked for once their path is clear.
            }
            if state.skipping.load(Ordering::Relaxed) && !frame.key {
                want_key = true;
                continue;
            }
            let taken = viewer.tx.try_send(frame.clone()).is_ok();
            state.skipping.store(!taken, Ordering::Relaxed);
            want_key |= !taken;
            sent |= taken;
        }
        let ask = {
            let mut limits = self.inner.limits.lock().unwrap();
            let now = Instant::now();
            if sent {
                limits.count(frame.data.len() + HEADER_LEN, now);
            }
            let ask = want_key && limits.last_ask.is_none_or(|t| now.duration_since(t) >= ASK_EVERY);
            if ask {
                limits.last_ask = Some(now);
            }
            ask
        };
        if ask {
            (self.inner.signal)(Signal::Keyframe);
        }
        self.inner.update_cap();
    }
}

impl Limits {
    fn count(&mut self, bytes: usize, now: Instant) {
        let elapsed = now.duration_since(self.since);
        if elapsed >= Duration::from_secs(1) {
            self.flowing = (self.bytes as f64 * 8.0 / elapsed.as_secs_f64()) as u32;
            self.bytes = 0;
            self.since = now;
        }
        self.bytes += bytes as u64;
    }
}

impl Inner {
    fn relayed(&self) -> bool {
        self.viewers.lock().unwrap().values().any(|v| current_path(&v.conn).0 == Route::Relayed)
    }

    /// A viewer's path clogged up, getting `carried` bits per second through.
    fn trouble(&self, id: EndpointId, carried: u32) {
        let relayed = self.relayed();
        let cap = {
            let mut limits = self.limits.lock().unwrap();
            let sending = effective(limits.rate.cap, relayed).unwrap_or(limits.flowing.max(carried)).max(MIN_CAP);
            limits.rate.trouble(sending, carried, Instant::now());
            limits.rate.cap
        };
        info!(viewer = %id.fmt_short(), carried, ?cap, "video fell behind, skipping ahead");
        self.update_cap();
    }

    /// Tells the sharer when the limit changed: raised after a calm while, and never above
    /// what a relayed viewer's path takes.
    fn update_cap(&self) {
        let relayed = self.relayed();
        let cap = {
            let mut limits = self.limits.lock().unwrap();
            limits.rate.calm(Instant::now());
            let cap = effective(limits.rate.cap, relayed);
            if limits.told == Some(cap) {
                return;
            }
            limits.told = Some(cap);
            cap
        };
        (self.signal)(Signal::Cap(cap));
    }
}

fn effective(cap: Option<u32>, relayed: bool) -> Option<u32> {
    if relayed { Some(cap.unwrap_or(RELAY_CAP).min(RELAY_CAP)) } else { cap }
}

/// A frame on its way. Dropping it gives up on whatever hasn't left yet.
struct InFlight {
    stream: SendStream,
    sent: Instant,
    /// Bytes this connection had sent when the frame was handed over.
    tx_before: u64,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let _ = self.stream.reset(0u32.into()); // Fails when it's through already: fine.
    }
}

async fn send_loop(
    id: EndpointId,
    conn: Connection,
    mut frames: mpsc::Receiver<Arc<VideoFrame>>,
    state: Arc<ViewerState>,
    fanout: Weak<Inner>,
) {
    if let Err(e) = send_frames(id, &conn, &mut frames, &state, &fanout).await {
        info!(viewer = %id.fmt_short(), "video send stopped: {e:#}");
    }
}

async fn send_frames(
    id: EndpointId,
    conn: &Connection,
    frames: &mut mpsc::Receiver<Arc<VideoFrame>>,
    state: &ViewerState,
    fanout: &Weak<Inner>,
) -> anyhow::Result<()> {
    let mut on_the_way: VecDeque<InFlight> = VecDeque::new();
    let mut first = true;
    let mut best_rtt = Duration::MAX;
    loop {
        // A clogged path makes the measured round trip longer too: go by the best one seen.
        let (route, rtt) = current_path(conn);
        best_rtt = best_rtt.min(rtt.unwrap_or(Duration::MAX));
        let late = LATE + if best_rtt == Duration::MAX { Duration::ZERO } else { best_rtt };

        let Some(oldest) = on_the_way.front() else {
            let Some(frame) = frames.recv().await else { return Ok(()) };
            on_the_way.push_back(send_frame(conn, &frame).await?);
            continue;
        };
        tokio::select! {
            biased;
            done = oldest.stream.stopped() => {
                done?;
                on_the_way.pop_front();
                if std::mem::take(&mut first) {
                    info!(viewer = %id.fmt_short(), %route, ?rtt, "first video frame got there");
                }
            }
            _ = tokio::time::sleep_until((oldest.sent + late).into()) => {
                state.clogged.store(true, Ordering::Release);
                state.skipping.store(true, Ordering::Relaxed);
                // The oldest goes through whatever it takes: on a really slow path that's how a
                // keyframe ever arrives. The ones after it are given up.
                on_the_way.truncate(1);
                let oldest = &on_the_way[0];
                oldest.stream.stopped().await?;
                let bytes = conn.stats().udp_tx.bytes.saturating_sub(oldest.tx_before);
                let carried = (bytes as f64 * 8.0 / oldest.sent.elapsed().as_secs_f64()) as u32;
                on_the_way.clear();
                while frames.try_recv().is_ok() {}
                let Some(fanout) = fanout.upgrade() else { return Ok(()) };
                fanout.trouble(id, carried);
                state.clogged.store(false, Ordering::Release);
                (fanout.signal)(Signal::Keyframe);
            }
            frame = frames.recv() => {
                let Some(frame) = frame else { return Ok(()) };
                on_the_way.push_back(send_frame(conn, &frame).await?);
            }
        }
    }
}

async fn send_frame(conn: &Connection, frame: &VideoFrame) -> anyhow::Result<InFlight> {
    let tx_before = conn.stats().udp_tx.bytes;
    let mut on_the_way = InFlight { stream: conn.open_uni().await?, sent: Instant::now(), tx_before };
    on_the_way.stream.write_all(&frame.header()).await?;
    on_the_way.stream.write_all(&frame.data).await?;
    on_the_way.stream.finish()?;
    Ok(on_the_way)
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
    /// Whether any frame could be shown yet.
    pub fn started(&self) -> bool {
        self.next.is_some()
    }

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

    #[test]
    fn the_limit_follows_the_path() {
        let mut t = Instant::now();
        let mut rate = Rate::new(t);
        rate.calm(t + HOLD);
        assert_eq!(rate.cap, None, "no trouble, no limit");
        rate.trouble(4_000_000, 1_000_000, t);
        assert_eq!(rate.cap, Some(2_000_000), "never below half at once");
        rate.trouble(2_000_000, 5_000_000, t);
        assert_eq!(rate.cap, Some(1_700_000), "always down after trouble");
        // Climbs back quickly, then waits below where it went wrong.
        t += CALM;
        rate.calm(t);
        assert_eq!(rate.cap, Some(1_700_000), "next step would be past the last trouble");
        t += HOLD;
        rate.calm(t);
        assert_eq!(rate.cap, Some(2_125_000));
        for _ in 0..200 {
            t += HOLD;
            rate.calm(t);
        }
        assert_eq!(rate.cap, None, "lifted in the end");
        rate.trouble(MIN_CAP, 0, t);
        assert_eq!(rate.cap, Some(MIN_CAP));
    }
}
