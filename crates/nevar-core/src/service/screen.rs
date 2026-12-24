//! Screen sharing inside a call: who shares, who watches whom, and the frames between them.
//!
//! Anyone in a call can share one screen or window. Others see that it's shared and choose to
//! watch; only watchers get the picture (each from the sharer directly), and the sharer only
//! encodes while someone watches. The sound comes along through music sharing, so it is
//! heard by everyone in the call and is kept out of the sharer's own mic.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use anyhow::{Context, Result};
use iroh::EndpointId;
use serde::Serialize;
use tracing::info;

use super::{
    CallSlot, Notice, PersonView, Service, Sharing, SharingSource,
    control::{CallId, Control, ScreenInfo},
};
use crate::{
    audio::app_capture::{AppCapture, AudioApp},
    screen::{
        sharer::{Ended, Quality, ShareControl, Sharer},
        sources::{self, Source},
        transport::{self, Arrival, Fanout, Reassembly, Signal},
        wire::VideoFrame,
    },
};

/// Where watched frames go: the app's video player.
pub type VideoSink = Arc<dyn Fn(&EndpointId, VideoFrame) + Send + Sync>;

/// Which sound goes along with a shared screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenAudio {
    None,
    /// The shared window's own app.
    Window,
    /// Another app, by process (for a whole screen).
    App(u32),
}

/// Screens in the call we're in.
#[derive(Default)]
pub(super) struct CallScreens {
    mine: Option<MyScreen>,
    /// Others sharing, by who.
    theirs: HashMap<EndpointId, ScreenInfo>,
    /// Whose screen we watch, and the order of their frames.
    watching: Option<(EndpointId, Reassembly)>,
}

struct MyScreen {
    _sharer: Sharer,
    control: ShareControl,
    fanout: Arc<Fanout>,
    info: ScreenInfo,
    quality: Quality,
}

impl CallScreens {
    /// `id` left the call.
    pub(super) fn remove(&mut self, id: &EndpointId) {
        self.theirs.remove(id);
        if self.watching.as_ref().is_some_and(|(w, _)| w == id) {
            self.watching = None;
        }
        if let Some(mine) = &self.mine {
            mine.fanout.remove(id);
            mine.control.set_watched(!mine.fanout.is_empty());
        }
    }

    pub(super) fn stop_mine(&mut self) {
        self.mine = None;
    }

    pub(super) fn views(&self, person: impl Fn(&EndpointId) -> PersonView) -> (Vec<ScreenView>, Option<MyScreenView>) {
        let mut theirs: Vec<ScreenView> = self
            .theirs
            .iter()
            .map(|(id, info)| ScreenView {
                person: person(id),
                title: info.title.clone(),
                audio: info.audio,
                watching: self.watching.as_ref().is_some_and(|(w, _)| w == id),
            })
            .collect();
        theirs.sort_by(|a, b| a.person.name.cmp(&b.person.name));
        let mine = self.mine.as_ref().map(|m| MyScreenView {
            title: m.info.title.clone(),
            audio: m.info.audio,
            quality: m.quality,
            viewers: m.fanout.viewers().iter().map(|id| person(id)).collect(),
        });
        (theirs, mine)
    }
}

/// Someone else's shared screen.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenView {
    pub person: PersonView,
    pub title: String,
    pub audio: bool,
    /// We're watching it.
    pub watching: bool,
}

/// Our shared screen.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MyScreenView {
    pub title: String,
    pub audio: bool,
    pub quality: Quality,
    pub viewers: Vec<PersonView>,
}

impl Service {
    /// Screens and windows that can be shared.
    pub fn screen_sources(&self) -> Vec<Source> {
        sources::list()
    }

    /// Shares a screen or window (from [`Service::screen_sources`]) with the call,
    /// replacing whatever we shared before, music included.
    pub fn share_screen(&self, source_id: &str, quality: Quality, audio: ScreenAudio) -> Result<()> {
        let source = sources::list()
            .into_iter()
            .find(|s| s.id == source_id)
            .context("that screen or window is gone")?;
        self.share_source(source, quality, audio)
    }

    /// Like [`Service::share_screen`], with the screen or window given directly.
    pub fn share_source(&self, source: Source, quality: Quality, audio: ScreenAudio) -> Result<()> {
        let call = self.active_call().context("screens can only be shared during a call")?;
        self.stop_screen();

        let fanout_slot: Arc<Mutex<Option<Arc<Fanout>>>> = Arc::default();
        let frames_to = fanout_slot.clone();
        let service = self.clone();
        let sharer = Sharer::start(
            &source,
            quality,
            move |frame| {
                if let Some(fanout) = &*frames_to.lock().unwrap() {
                    fanout.send(frame);
                }
            },
            move |ended| service.screen_ended(call, ended),
        )?;
        let control = sharer.control();
        let steer = control.clone();
        let fanout = Arc::new(Fanout::new(self.0.rt.clone(), move |signal| match signal {
            Signal::Keyframe => steer.keyframe(),
            Signal::Cap(cap) => steer.set_cap(cap),
        }));
        *fanout_slot.lock().unwrap() = Some(fanout.clone());

        let sound = match audio {
            ScreenAudio::None => None,
            ScreenAudio::Window => source.pid,
            ScreenAudio::App(pid) => Some(pid),
        };
        let mut info = ScreenInfo { title: source.name.clone(), audio: false };
        if let Some(pid) = sound {
            let app = AudioApp { pid, name: source.app.clone().unwrap_or_else(|| source.name.clone()), active: true };
            match self.music_feed().and_then(|feed| AppCapture::start(&app, feed)) {
                Ok(capture) => {
                    self.set_sharing(Sharing { name: info.title.clone(), _source: SharingSource::App(capture) })?;
                    info.audio = true;
                }
                Err(e) => self.notice(Notice::Error { message: format!("ekranın sesi paylaşılamadı: {e:#}") }),
            }
        }

        let members = {
            let mut slot = self.0.call.lock().unwrap();
            let g = slot.group(call).context("the call ended")?;
            g.screens.mine = Some(MyScreen { _sharer: sharer, control, fanout, info: info.clone(), quality });
            g.members.clone()
        };
        info!(title = %info.title, audio = info.audio, "sharing a screen");
        for id in members {
            self.send(&id, Control::Screen { call, sharing: Some(info.clone()) });
        }
        self.changed();
        Ok(())
    }

    /// Changes size, frame rate, bitrate or pointer while sharing.
    pub fn set_screen_quality(&self, quality: Quality) {
        if let CallSlot::InCall(g) = &mut *self.0.call.lock().unwrap()
            && let Some(mine) = &mut g.screens.mine
        {
            mine.quality = quality;
            mine.control.set_quality(quality);
        }
        self.changed();
    }

    pub fn stop_screen(&self) {
        let (call, members, audio) = {
            let mut slot = self.0.call.lock().unwrap();
            let CallSlot::InCall(g) = &mut *slot else { return };
            let Some(mine) = g.screens.mine.take() else { return };
            if mine.info.audio {
                g.music = None;
            }
            (g.id, g.members.clone(), mine.info.audio)
        };
        info!(audio, "stopped sharing the screen");
        for id in members {
            self.send(&id, Control::Screen { call, sharing: None });
        }
        self.changed();
    }

    /// Starts or stops watching `sharer`'s screen. Watching one stops watching another.
    pub fn watch_screen(&self, sharer: &EndpointId, on: bool) {
        let (call, before) = {
            let mut slot = self.0.call.lock().unwrap();
            let CallSlot::InCall(g) = &mut *slot else { return };
            if on && !g.screens.theirs.contains_key(sharer) {
                return;
            }
            let before = g.screens.watching.take().map(|(w, _)| w);
            if on {
                g.screens.watching = Some((*sharer, Reassembly::default()));
            }
            (g.id, before)
        };
        if let Some(before) = before.filter(|b| !on || b != sharer) {
            self.send(&before, Control::Watch { call, on: false });
        }
        if on {
            self.send(sharer, Control::Watch { call, on: true });
        }
        self.changed();
    }

    /// Where watched frames go. Set by the app once.
    pub fn set_video_sink(&self, sink: Option<VideoSink>) {
        *self.0.video_sink.lock().unwrap() = sink;
    }

    pub(super) fn on_screen_message(&self, from: EndpointId, msg: Control) {
        match msg {
            Control::Screen { call, sharing } => {
                let stopped_watching = {
                    let mut slot = self.0.call.lock().unwrap();
                    let Some(g) = slot.group(call) else { return };
                    if !g.members.contains(&from) {
                        return;
                    }
                    match sharing {
                        Some(info) => {
                            g.screens.theirs.insert(from, info);
                            false
                        }
                        None => {
                            g.screens.theirs.remove(&from);
                            let was = g.screens.watching.as_ref().is_some_and(|(w, _)| *w == from);
                            if was {
                                g.screens.watching = None;
                            }
                            was
                        }
                    }
                };
                if stopped_watching {
                    self.notice(Notice::ScreenEnded { name: self.display_name(&from) });
                }
                self.changed();
            }
            Control::Watch { call, on } => {
                let Some(conn) = self.0.peers.lock().unwrap().get(&from).map(|p| p.conn.clone()) else { return };
                {
                    let mut slot = self.0.call.lock().unwrap();
                    let Some(g) = slot.group(call) else { return };
                    let member = g.members.contains(&from);
                    let Some(mine) = &g.screens.mine else { return };
                    if on && member {
                        mine.fanout.add(from, conn);
                    } else {
                        mine.fanout.remove(&from);
                    }
                    mine.control.set_watched(!mine.fanout.is_empty());
                }
                self.changed();
            }
            Control::Keyframe { call } => {
                if let Some(g) = self.0.call.lock().unwrap().group(call)
                    && let Some(mine) = &g.screens.mine
                {
                    mine.control.keyframe();
                }
            }
            _ => unreachable!("only screen messages come here"),
        }
    }

    /// A video frame from `from`, read off our connection with them.
    pub(super) fn on_video(&self, from: EndpointId, frame: VideoFrame) {
        let (call, arrival) = {
            let mut slot = self.0.call.lock().unwrap();
            let CallSlot::InCall(g) = &mut *slot else { return };
            let Some((watched, order)) = &mut g.screens.watching else { return };
            if *watched != from {
                return;
            }
            let started = order.started();
            let arrival = order.arrive(&frame, Instant::now());
            if !started && order.started() {
                info!(sharer = %from.fmt_short(), w = frame.width, h = frame.height, bytes = frame.data.len(), "first video frame arrived");
            }
            (g.id, arrival)
        };
        match arrival {
            Arrival::Show => {
                let sink = self.0.video_sink.lock().unwrap().clone();
                if let Some(sink) = sink {
                    sink(&from, frame);
                }
            }
            Arrival::Skip(true) => self.send(&from, Control::Keyframe { call }),
            Arrival::Skip(false) => {}
        }
    }

    /// Tells a newcomer to the call about our screen.
    pub(super) fn screen_to_newcomer(&self, call: CallId, peer: EndpointId) {
        let info = match &*self.0.call.lock().unwrap() {
            CallSlot::InCall(g) if g.id == call => g.screens.mine.as_ref().map(|m| m.info.clone()),
            _ => None,
        };
        if let Some(info) = info {
            self.send(&peer, Control::Screen { call, sharing: Some(info) });
        }
    }

    /// Starts reading video frames on a fresh connection.
    pub(super) fn receive_video(&self, peer: EndpointId, conn: iroh::endpoint::Connection) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        self.0.rt.spawn(transport::receive(conn, move |frame| service.on_video(peer, frame)))
    }

    fn screen_ended(&self, call: CallId, ended: Ended) {
        let ours = match &*self.0.call.lock().unwrap() {
            CallSlot::InCall(g) => g.id == call && g.screens.mine.is_some(),
            _ => false,
        };
        if !ours {
            return;
        }
        self.stop_screen();
        let message = match ended {
            Ended::SourceGone => "Paylaştığın pencere kapandı; ekran paylaşımı bitti.".to_string(),
            Ended::Failed(why) => format!("Ekran paylaşımı durdu: {why}"),
        };
        self.notice(Notice::Error { message });
    }

    fn active_call(&self) -> Option<CallId> {
        match &*self.0.call.lock().unwrap() {
            CallSlot::InCall(g) if !g.members.is_empty() => Some(g.id),
            _ => None,
        }
    }
}
