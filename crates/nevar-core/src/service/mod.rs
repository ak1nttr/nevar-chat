//! The running app: friends, presence and calls, on top of [`Node`] and [`Call`].
//!
//! The service keeps one connection open to every friend who is online. Each
//! connection carries a control stream (relationship, names, call signaling)
//! and, during a call, voice datagrams. The UI drives it through the methods
//! here and redraws from [`Service::state`] whenever an [`Event`] arrives.
//!
//! A call is a mesh: everyone in it talks to everyone else directly. Anyone in a
//! call can ring another friend in; once they answer, they join every other member
//! themselves ([`Control::Join`]) and learn about anyone they missed from the replies
//! ([`Control::Members`]). Members who aren't friends with each other connect anyway
//! for the length of the call ("guests"), and that connection goes away with it.
//!
//! Whoever started a call is its host and may take people out of it or silence them.
//! When the host leaves, every remaining member picks the same successor: the smallest ID.

mod activity;
pub mod control;
mod screen;

pub use screen::{MyScreenView, ScreenAudio, ScreenView, VideoSink};

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use iroh::{
    SecretKey,
    endpoint::{Connection, RecvStream, SendStream, Side},
};
use serde::Serialize;
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinHandle,
};
use tracing::{debug, info, warn};

use crate::{
    EndpointId, Node,
    files::{self, Attachment, FileHash, FileKind, Files},
    audio::device::{self, DeviceList},
    chat::{self, History, HistoryStore, Message},
    identity,
    node::Route,
    ptt,
    store::{Contact, ContactState, Settings, Store, Stored},
    audio::{
        StereoFrame,
        app_capture::{self, AppCapture, AudioApp},
        virtual_card::MicSource,
    },
    voice::{AudioDevices, Call, Controls},
};
use crate::{
    room_chat::{Happening, Line, RoomChatStore, RoomChats, RoomMessage},
    rooms::{self, Change, Op, RoomId, RoomState, Role},
};
use control::{CallId, Control, Member, ROOM_MESSAGES_PER_MESSAGE, ROOM_OPS_PER_MESSAGE, Relation};

/// How often we try to reach friends who aren't connected.
const DIAL_INTERVAL: Duration = Duration::from_secs(10);
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// An unanswered ring gives up after this long.
const RING_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a newcomer keeps trying to reach a call member it has no connection to.
const JOIN_TIMEOUT: Duration = Duration::from_secs(20);
/// QUIC close code for a connection dropped because a better duplicate exists.
const CLOSE_DUPLICATE: u32 = 1;
const CLOSE_NOT_FRIENDS: u32 = 2;
/// They run a nevar too old to talk to.
const CLOSE_OUTDATED: u32 = 3;
/// Room messages younger than this get a notice when they arrive; older ones are a backlog.
const RECENT_MS: u64 = 2 * 60 * 1000;
/// Most people talking in one room at once; it's a mesh, like calls.
pub const MAX_ROOM_VOICES: usize = 10;
const MAX_NAME_LEN: usize = 32;

/// Something the UI should react to.
#[derive(Debug, Clone)]
pub enum Event {
    /// Anything in [`AppState`] changed; re-read it.
    StateChanged,
    /// Something to tell the user about once.
    Notice(Notice),
}

/// One-off messages for the user; the UI words them.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Notice {
    FriendRequest { name: String },
    FriendAccepted { name: String },
    /// They turned down our call, or were busy.
    CallDeclined { name: String },
    NoAnswer { name: String },
    MissedCall { name: String },
    /// The call's host took us out of it.
    Removed { name: String },
    /// The call's host turned our mic off.
    Silenced { name: String },
    /// The call's host turned our mic back on.
    Unsilenced { name: String },
    ConnectionLost { name: String },
    /// A text message arrived. `from` is their friend code, so the UI can tell
    /// whether that chat is already open.
    Message { from: String, name: String, text: String },
    /// `by` invited us into a room.
    RoomInvite { room: String, name: String, by: String },
    /// Someone who manages the room took us out of it.
    RoomRemoved { name: String },
    /// Its owner deleted the room.
    RoomDeleted { name: String },
    /// `who` wrote in a room's chat.
    RoomMessage { room: String, name: String, who: String, text: String },
    /// `who` went into a room we asked to hear about.
    RoomEntered { room: String, name: String, who: String },
    /// `name` stopped sharing the screen we were watching.
    ScreenEnded { name: String },
    Error { message: String },
}

/// Everything the UI shows, as one snapshot.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub me: Me,
    pub contacts: Vec<ContactView>,
    /// Rooms we're in or invited to, by name.
    pub rooms: Vec<RoomView>,
    pub call: Option<CallView>,
    pub settings: Settings,
    pub muted: bool,
    pub deafened: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    /// My friend code.
    pub id: String,
    pub name: String,
    /// Reachable through the relays, so friends can find us.
    pub online: bool,
    /// The game running here, whether or not friends see it (see `Settings::show_playing`).
    pub playing: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContactView {
    pub id: String,
    pub name: String,
    pub state: ContactState,
    pub online: bool,
    /// They're in a call (or being rung into one) right now.
    pub in_call: bool,
    /// Messages from them not read yet.
    pub unread: u32,
    /// They tried to reach us with a nevar too old to talk to.
    pub outdated: bool,
    /// The game they're playing.
    pub playing: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomView {
    /// A number too big for JavaScript, so a string.
    pub id: String,
    pub name: String,
    /// `None` while we're only invited.
    pub role: Option<Role>,
    /// Who invited us, while we haven't answered.
    pub invited_by: Option<String>,
    /// Owner first, then moderators, then everyone else, by name.
    pub members: Vec<RoomMemberView>,
    /// Invited and not answered yet.
    pub invited: Vec<RoomMemberView>,
    /// We get a notification when someone goes in.
    pub notify: bool,
    /// Chat messages not read yet.
    pub unread: u32,
}

/// One line of a room's chat: a message, or someone coming or going.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomLineView {
    /// Unique within the room.
    pub key: String,
    /// "message", "joined", "left" or "removed".
    pub kind: &'static str,
    /// We wrote it, or it's about us.
    pub from_me: bool,
    pub author_id: String,
    pub author: String,
    pub text: String,
    pub at_ms: u64,
    pub file: Option<FileView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomMemberView {
    pub id: String,
    pub name: String,
    pub role: Option<Role>,
    pub online: bool,
    /// In the room's voice right now.
    pub here: bool,
    /// One of our friends.
    pub friend: bool,
    /// The game they're playing.
    pub playing: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    /// Unique within this chat.
    pub key: String,
    pub from_me: bool,
    /// Ours, and they don't have it yet.
    pub waiting: bool,
    pub text: String,
    pub at_ms: u64,
    pub file: Option<FileView>,
}

/// A file in a message, and how far along getting it is.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileView {
    /// Names the file for downloading, opening and showing it.
    pub hash: String,
    pub name: String,
    pub size: u64,
    pub kind: FileKind,
    /// Small JPEG, base64, for images.
    pub preview: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// "ready", "downloading", "failed" (nobody online had it) or "missing" (not fetched yet).
    pub state: &'static str,
    /// Bytes we have so far.
    pub done: u64,
    /// On disk, once it's here.
    pub path: Option<String>,
}

/// Where a file to share comes from.
pub enum FileSource {
    Path(PathBuf),
    /// Pasted in, such as a screenshot.
    Bytes { name: String, bytes: Vec<u8> },
}

/// A file on its way to us.
#[derive(Debug, Clone)]
struct Download {
    done: u64,
    /// Nobody we could reach had it; the user can try again.
    failed: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonView {
    pub id: String,
    pub name: String,
    /// How loud they play for us in calls: 1.0 as sent, 0 to 2.
    pub volume: f32,
    /// We host the call and turned their mic off; they haven't turned it back on.
    pub silenced: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicTestView {
    /// The cleaned-up mic signal.
    pub level: f32,
    /// Whether this would go out in a call right now (voice detected, push-to-talk held, ...).
    pub transmitting: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallView {
    pub phase: CallPhase,
    /// Who is ringing us (incoming calls only).
    pub caller: Option<PersonView>,
    /// The people we're talking with, in the order they joined. For an incoming call:
    /// the people already in the call besides the caller.
    pub members: Vec<PersonView>,
    /// People we rang into the call who haven't answered yet.
    pub ringing: Vec<PersonView>,
    /// Unix milliseconds when the first person joined (active calls only).
    pub since_ms: Option<u64>,
    /// The app whose sound we share into the call, if any.
    pub sharing: Option<String>,
    /// Friend code of whoever runs the call (may be us), once known. In a room, its owner.
    pub host: Option<String>,
    /// We may silence people or take them out: we host the call, or manage the room.
    pub can_moderate: bool,
    /// The room this is the voice of.
    pub room: Option<String>,
    pub room_name: Option<String>,
    /// Others sharing their screen in the call.
    pub screens: Vec<ScreenView>,
    /// Our shared screen.
    pub my_screen: Option<MyScreenView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CallPhase {
    /// We're ringing people and nobody has answered yet.
    Outgoing,
    /// Someone is ringing us.
    Incoming,
    Active,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallStatsView {
    /// The worst path in the call: "relayed" if anyone's voice goes through a relay.
    pub route: String,
    /// The slowest member's round trip.
    pub ping_ms: Option<u64>,
    pub buffer_ms: u64,
    pub lost: u64,
    pub recovered: u64,
    pub mic_level: f32,
    /// Everyone's voices together.
    pub speaker_level: f32,
    pub transmitting: bool,
    pub peers: Vec<PeerStatsView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerStatsView {
    pub id: String,
    pub route: String,
    pub ping_ms: Option<u64>,
    pub buffer_ms: u64,
    pub lost: u64,
    pub recovered: u64,
    /// Their voice as we last played it.
    pub level: f32,
    /// Music they share, as last played; zero when they aren't sharing (or it's quiet).
    pub music_level: f32,
}

/// Someone ringing us into their call.
struct Ring {
    call: CallId,
    from: EndpointId,
    /// Already talking in that call, besides `from`, with the names the caller knows them by.
    members: Vec<Member>,
}

/// The call we're in, from our side.
struct GroupCall {
    id: CallId,
    /// The room whose voice this is: then `id` is the room's ID, and the call doesn't
    /// end when everyone else leaves.
    room: Option<RoomId>,
    /// Us.
    me: EndpointId,
    /// Who may take people out or silence them. `None` until a member tells us.
    host: Option<EndpointId>,
    /// As host: members whose mic we turned off, until they or we turn it back on.
    silenced: HashSet<EndpointId>,
    /// Mic and speakers, opened when the first person joins.
    audio: Option<Call>,
    /// The people we're talking with, in the order they joined.
    members: Vec<EndpointId>,
    /// People we rang who haven't answered, and since when.
    ringing: HashMap<EndpointId, Instant>,
    /// Members we still have to connect to before we can join them.
    connecting: HashSet<EndpointId>,
    /// When the first person joined.
    since: Option<SystemTime>,
    /// Music we're sharing into the call.
    music: Option<Sharing>,
    /// Shared screens: ours, and others'.
    screens: screen::CallScreens,
}

/// Music we share. Dropping it stops the sharing.
struct Sharing {
    /// What it's from, e.g. "Spotify".
    name: String,
    _source: SharingSource,
}

enum SharingSource {
    App(#[allow(dead_code, reason = "kept for its Drop")] AppCapture),
    Generated(#[allow(dead_code, reason = "kept for its Drop")] Generator),
}

/// Calls a function for each 20 ms of music, in real time, until dropped. For the test bot.
struct Generator(Arc<AtomicBool>);

impl Drop for Generator {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl GroupCall {
    fn new(id: CallId, me: EndpointId, host: Option<EndpointId>) -> Self {
        Self {
            id,
            room: None,
            me,
            host,
            silenced: HashSet::new(),
            audio: None,
            members: Vec::new(),
            ringing: HashMap::new(),
            connecting: HashSet::new(),
            since: None,
            music: None,
            screens: screen::CallScreens::default(),
        }
    }

    /// Nobody in it and nobody on the way: the call is over. A room's never is.
    fn is_empty(&self) -> bool {
        self.room.is_none() && self.members.is_empty() && self.ringing.is_empty() && self.connecting.is_empty()
    }

    fn involves(&self, id: &EndpointId) -> bool {
        self.members.contains(id) || self.ringing.contains_key(id) || self.connecting.contains(id)
    }

    /// Takes `id` out of the call. Returns whether they were talking in it.
    fn remove(&mut self, id: &EndpointId) -> bool {
        self.ringing.remove(id);
        self.connecting.remove(id);
        let was_member = self.members.contains(id);
        self.members.retain(|m| m != id);
        self.silenced.remove(id);
        self.screens.remove(id);
        if let Some(audio) = &self.audio {
            audio.remove_peer(id);
        }
        // Alone in a room: let go of the mic and speakers until someone comes.
        if self.room.is_some() && self.members.is_empty() {
            self.audio = None;
            self.music = None;
            self.screens.stop_mine();
            self.since = None;
        }
        // The host left: everyone still here picks the same successor.
        if self.host == Some(*id) {
            self.host = self.members.iter().chain([&self.me]).min().copied();
        }
        was_member
    }

    fn others(&self, except: &EndpointId) -> Vec<EndpointId> {
        self.members.iter().filter(|m| *m != except).copied().collect()
    }
}

enum CallSlot {
    Idle,
    Ringing(Ring),
    InCall(GroupCall),
}

impl CallSlot {
    fn call_id(&self) -> Option<CallId> {
        match self {
            CallSlot::Idle => None,
            CallSlot::Ringing(r) => Some(r.call),
            CallSlot::InCall(g) => Some(g.id),
        }
    }

    fn involves(&self, id: &EndpointId) -> bool {
        match self {
            CallSlot::Idle => false,
            CallSlot::Ringing(r) => r.from == *id || r.members.iter().any(|m| m.id == *id),
            CallSlot::InCall(g) => g.involves(id),
        }
    }

    /// The call with this ID, if we're in it.
    fn group(&mut self, call: CallId) -> Option<&mut GroupCall> {
        match self {
            CallSlot::InCall(g) if g.id == call => Some(g),
            _ => None,
        }
    }
}

/// A live connection to one peer.
struct Peer {
    conn: Connection,
    /// The call or room they told us they're in.
    call: Option<CallId>,
    /// The game they told us they're playing.
    playing: Option<String>,
    tx: mpsc::UnboundedSender<Control>,
    /// Writing and reading control messages, handing out files, receiving video.
    tasks: [JoinHandle<()>; 4],
}

impl Drop for Peer {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

type EventSink = Box<dyn Fn(Event) + Send + Sync>;

/// Where calls get their sound.
pub enum AudioMode {
    /// The mic and speakers from the settings.
    Devices,
    /// None at all: calls track who's in them but never touch the sound card. For tests.
    Off,
    /// A virtual sound card; each call gets a fresh mic signal from this. For the test bot.
    Virtual(Box<dyn Fn() -> Box<dyn MicSource> + Send + Sync>),
}

struct Inner {
    node: Node,
    /// Our identity, for signing room changes.
    key: SecretKey,
    /// Peers who reached us with an old nevar, until they come back with a new one.
    outdated: Mutex<HashSet<EndpointId>>,
    store: Store,
    stored: Mutex<Stored>,
    peers: Mutex<HashMap<EndpointId, Peer>>,
    dialing: Mutex<HashSet<EndpointId>>,
    /// Call members who aren't our friends, with the names they gave. Only kept during a call.
    guests: Mutex<HashMap<EndpointId, String>>,
    history_store: HistoryStore,
    /// Taken on its own, never together with another lock.
    history: Mutex<History>,
    files: Arc<Files>,
    downloads: Mutex<HashMap<FileHash, Download>>,
    /// When each friend last got a message notice, so a backlog makes one, not dozens.
    last_dm_notice: Mutex<HashMap<EndpointId, Instant>>,
    /// Two files at a time, so a pile of pictures doesn't choke a call.
    download_slots: Semaphore,
    room_chat_store: RoomChatStore,
    /// Taken on its own, never together with another lock.
    room_chats: Mutex<RoomChats>,
    /// Mic and speakers open for a mic test, outside any call. Taken on its own.
    mic_test: Mutex<Option<Call>>,
    /// The call whose host turned our mic off, until we or they turn it back on.
    silenced_in: Mutex<Option<CallId>>,
    /// The game running here, as the activity watcher last saw it. Taken on its own.
    playing: Mutex<Option<String>>,
    /// Where frames of the screen we watch go. Taken on its own.
    video_sink: Mutex<Option<VideoSink>>,
    // Lock order: `stored`, then `peers`, then `call`, then `guests`. Never send while
    // holding `call`: sending takes `peers`.
    call: Mutex<CallSlot>,
    controls: Arc<Controls>,
    ptt: ptt::PushToTalk,
    online: AtomicBool,
    audio: AudioMode,
    on_event: EventSink,
    /// Every background task goes through this, so methods are safe to call from any
    /// thread, including a UI thread outside the async runtime.
    rt: tokio::runtime::Handle,
}

#[derive(Clone)]
pub struct Service(Arc<Inner>);

impl Service {
    /// Loads identity and state from `data_dir` and starts connecting to friends.
    pub async fn start(data_dir: &Path, on_event: impl Fn(Event) + Send + Sync + 'static) -> Result<Self> {
        Self::start_with(data_dir, AudioMode::Devices, on_event).await
    }

    /// Like [`Service::start`], but calls never open the mic or speakers. For tests.
    pub async fn start_without_audio(
        data_dir: &Path,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::start_with(data_dir, AudioMode::Off, on_event).await
    }

    /// Starts with calls that use `audio` for sound. [`Service::start`] uses the sound card.
    pub async fn start_with(
        data_dir: &Path,
        audio: AudioMode,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let key = identity::load_or_create(&data_dir.join("identity.key"))?;
        let store = Store::new(data_dir);
        let mut stored = store.load()?;
        if stored.name.trim().is_empty() {
            stored.name = default_name();
        }
        let history_store = HistoryStore::new(data_dir);
        let history = history_store.load().unwrap_or_else(|e| {
            warn!("message history unreadable, starting fresh: {e:#}");
            History::default()
        });
        let files = Arc::new(Files::open(&data_dir.join("files"))?);
        let room_chat_store = RoomChatStore::new(data_dir);
        let room_chats = room_chat_store.load().unwrap_or_else(|e| {
            warn!("room messages unreadable, starting fresh: {e:#}");
            RoomChats::default()
        });
        let node = Node::bind(key.clone()).await?;
        let controls = Arc::new(Controls::default());
        let ptt = ptt::PushToTalk::start(controls.clone());

        let service = Self(Arc::new(Inner {
            node,
            key,
            outdated: Mutex::default(),
            store,
            stored: Mutex::new(stored),
            peers: Mutex::default(),
            dialing: Mutex::default(),
            guests: Mutex::default(),
            history_store,
            history: Mutex::new(history),
            files,
            downloads: Mutex::default(),
            last_dm_notice: Mutex::default(),
            download_slots: Semaphore::new(2),
            room_chat_store,
            room_chats: Mutex::new(room_chats),
            mic_test: Mutex::new(None),
            silenced_in: Mutex::new(None),
            playing: Mutex::new(None),
            video_sink: Mutex::new(None),
            call: Mutex::new(CallSlot::Idle),
            controls,
            ptt,
            online: AtomicBool::new(false),
            audio,
            on_event: Box::new(on_event),
            rt: tokio::runtime::Handle::current(),
        }));
        service.apply_settings(&service.0.stored.lock().unwrap().settings.clone());

        service.0.rt.spawn(service.clone().accept_loop());
        service.0.rt.spawn(service.clone().dial_loop());
        service.0.rt.spawn({
            let s = service.clone();
            async move {
                s.0.node.wait_online().await;
                s.0.online.store(true, Ordering::Relaxed);
                info!("online as {}", s.0.node.id());
                s.changed();
            }
        });
        Ok(service)
    }

    pub async fn shutdown(&self) {
        self.stop_mic_test();
        self.hang_up();
        self.0.peers.lock().unwrap().clear();
        self.0.node.shutdown().await;
    }

    // ----- state for the UI -----

    pub fn state(&self) -> AppState {
        let unread: HashMap<EndpointId, u32> = {
            let history = self.0.history.lock().unwrap();
            history.chats.iter().map(|(id, c)| (*id, c.unread)).collect()
        };
        let outdated = self.0.outdated.lock().unwrap().clone();
        let room_unread: HashMap<RoomId, u32> = {
            let chats = self.0.room_chats.lock().unwrap();
            chats.rooms.iter().map(|(id, c)| (*id, c.unread)).collect()
        };
        let me = self.0.node.id();
        let playing_here = self.0.playing.lock().unwrap().clone();
        let stored = self.0.stored.lock().unwrap();
        let peers = self.0.peers.lock().unwrap();
        let my_call = self.0.call.lock().unwrap().call_id();
        let contacts = stored
            .contacts
            .iter()
            .filter(|(_, c)| c.state != ContactState::Declined)
            .map(|(id, c)| ContactView {
                id: id.to_string(),
                name: c.name.clone(),
                state: c.state,
                online: c.state == ContactState::Friend && peers.contains_key(id),
                in_call: c.state == ContactState::Friend && peers.get(id).is_some_and(|p| p.call.is_some()),
                unread: unread.get(id).copied().unwrap_or(0),
                outdated: outdated.contains(id),
                playing: peers.get(id).filter(|_| c.state == ContactState::Friend).and_then(|p| p.playing.clone()),
            })
            .collect();

        let name_of = |id: &EndpointId, room: &RoomState| {
            if *id == me {
                return stored.name.clone();
            }
            stored
                .contacts
                .get(id)
                .map(|c| c.name.clone())
                .or_else(|| stored.names.get(id).cloned())
                .or_else(|| room.names.get(id).cloned())
                .unwrap_or_else(|| id.fmt_short().to_string())
        };
        let mut rooms: Vec<RoomView> = stored
            .rooms
            .states()
            .filter(|r| r.is_member(&me) || r.is_invited(&me))
            .map(|r| {
                let view = |id: &EndpointId| RoomMemberView {
                    id: id.to_string(),
                    name: name_of(id, &r),
                    role: r.role(id),
                    online: *id == me || peers.contains_key(id),
                    here: if *id == me {
                        my_call == Some(r.id)
                    } else {
                        r.is_member(id) && peers.get(id).is_some_and(|p| p.call == Some(r.id))
                    },
                    friend: stored.contacts.get(id).is_some_and(|c| c.state == ContactState::Friend),
                    playing: if *id == me {
                        shown_playing(&stored.settings, playing_here.as_deref())
                    } else {
                        peers.get(id).and_then(|p| p.playing.clone())
                    },
                };
                let mut members: Vec<_> = r.members.keys().map(view).collect();
                members.sort_by(|a, b| (a.role, a.name.to_lowercase()).cmp(&(b.role, b.name.to_lowercase())));
                let mut invited: Vec<_> = r.invited.keys().map(view).collect();
                invited.sort_by_key(|m| m.name.to_lowercase());
                RoomView {
                    id: r.id.to_string(),
                    name: r.name.clone(),
                    role: r.role(&me),
                    invited_by: r.invited.get(&me).map(|by| name_of(by, &r)),
                    members,
                    invited,
                    notify: stored.rooms.notify.contains(&r.id),
                    unread: room_unread.get(&r.id).copied().unwrap_or(0),
                }
            })
            .collect();
        rooms.sort_by_key(|r| r.name.to_lowercase());
        drop(peers);
        let room_of_call = |call: CallId| stored.rooms.state(call).filter(|r| r.is_member(&me));

        let call = {
            let slot = self.0.call.lock().unwrap();
            let guests = self.0.guests.lock().unwrap();
            let volume = |id: &EndpointId| stored.volumes.get(id).copied().unwrap_or(1.0);
            let person = |id: &EndpointId| PersonView {
                id: id.to_string(),
                volume: volume(id),
                silenced: false,
                name: stored
                    .contacts
                    .get(id)
                    .map(|c| c.name.clone())
                    .or_else(|| stored.names.get(id).cloned())
                    .or_else(|| guests.get(id).cloned())
                    .or_else(|| stored.rooms.states().find_map(|r| r.names.get(id).cloned()))
                    .unwrap_or_else(|| id.fmt_short().to_string()),
            };
            match &*slot {
                CallSlot::Idle => None,
                CallSlot::Ringing(r) => Some(CallView {
                    phase: CallPhase::Incoming,
                    caller: Some(person(&r.from)),
                    // Not necessarily our friends: use the names the caller gave.
                    members: r
                        .members
                        .iter()
                        .map(|m| PersonView {
                            id: m.id.to_string(),
                            volume: volume(&m.id),
                            silenced: false,
                            name: stored.contacts.get(&m.id).map_or_else(|| m.name.clone(), |c| c.name.clone()),
                        })
                        .collect(),
                    ringing: Vec::new(),
                    since_ms: None,
                    sharing: None,
                    host: None,
                    can_moderate: false,
                    room: None,
                    room_name: room_of_call(r.call).map(|r| r.name),
                    screens: Vec::new(),
                    my_screen: None,
                }),
                CallSlot::InCall(g) => {
                    let mut ringing: Vec<_> = g.ringing.iter().collect();
                    ringing.sort_by_key(|(_, since)| **since);
                    let room = g.room.and_then(room_of_call);
                    let phase = if g.members.is_empty() && room.is_none() { CallPhase::Outgoing } else { CallPhase::Active };
                    let (screens, my_screen) = g.screens.views(&person);
                    Some(CallView {
                        phase,
                        caller: None,
                        members: g
                            .members
                            .iter()
                            .map(|id| PersonView { silenced: g.silenced.contains(id), ..person(id) })
                            .collect(),
                        ringing: ringing.into_iter().map(|(id, _)| person(id)).collect(),
                        since_ms: g.since.map(unix_ms),
                        sharing: g.music.as_ref().map(|m| m.name.clone()),
                        host: match &room {
                            Some(r) => Some(r.owner.to_string()),
                            None => g.host.map(|h| h.to_string()),
                        },
                        can_moderate: match &room {
                            Some(r) => r.manages(&me),
                            None => g.host == Some(me),
                        },
                        room: room.as_ref().map(|r| r.id.to_string()),
                        room_name: room.map(|r| r.name),
                        screens,
                        my_screen,
                    })
                }
            }
        };

        AppState {
            me: Me {
                id: self.0.node.id().to_string(),
                name: stored.name.clone(),
                online: self.0.online.load(Ordering::Relaxed),
                playing: playing_here,
            },
            contacts,
            rooms,
            call,
            settings: stored.settings.clone(),
            muted: self.0.controls.muted(),
            deafened: self.0.controls.deafened(),
        }
    }

    pub fn call_stats(&self) -> Option<CallStatsView> {
        let slot = self.0.call.lock().unwrap();
        let CallSlot::InCall(GroupCall { audio: Some(audio), .. }) = &*slot else { return None };
        let s = audio.stats();
        drop(slot);

        let route_name = |r: Route| match r {
            Route::Direct => "direct",
            Route::Relayed => "relayed",
            Route::Unknown => "unknown",
        };
        let peers: Vec<PeerStatsView> = s
            .peers
            .iter()
            .map(|p| PeerStatsView {
                id: p.id.to_string(),
                route: route_name(p.route).into(),
                ping_ms: p.rtt.map(|r| r.as_millis() as u64),
                buffer_ms: p.jitter.target as u64 * 20,
                lost: p.jitter.lost,
                recovered: p.jitter.recovered,
                level: p.level,
                music_level: p.music_level,
            })
            .collect();
        let route = if s.peers.iter().any(|p| p.route == Route::Relayed) {
            Route::Relayed
        } else if s.peers.iter().any(|p| p.route == Route::Unknown) {
            Route::Unknown
        } else {
            Route::Direct
        };
        Some(CallStatsView {
            route: route_name(route).into(),
            ping_ms: peers.iter().filter_map(|p| p.ping_ms).max(),
            buffer_ms: peers.iter().map(|p| p.buffer_ms).max().unwrap_or(0),
            lost: peers.iter().map(|p| p.lost).sum(),
            recovered: peers.iter().map(|p| p.recovered).sum(),
            mic_level: s.mic_level,
            speaker_level: s.speaker_level,
            transmitting: s.transmitting,
            peers,
        })
    }

    pub fn devices(&self) -> Result<DeviceList> {
        device::list_devices()
    }

    pub fn controls(&self) -> &Arc<Controls> {
        &self.0.controls
    }

    // ----- profile and settings -----

    pub fn set_name(&self, name: &str) -> Result<()> {
        let name = clean_name(name)?;
        self.update_stored(|s| s.name = name);
        self.broadcast_hello();
        Ok(())
    }

    pub fn set_settings(&self, settings: Settings) {
        let old = self.0.stored.lock().unwrap().settings.clone();
        let shown_before = self.shown_playing();
        self.apply_settings(&settings);
        self.update_stored(|s| s.settings = settings.clone());
        self.playing_changed(shown_before);
        if old.mic != settings.mic || old.speakers != settings.speakers {
            self.restart_call_audio();
            if self.0.mic_test.lock().unwrap().is_some() {
                self.stop_mic_test();
                if let Err(e) = self.start_mic_test() {
                    self.notice(Notice::Error { message: format!("{e:#}") });
                }
            }
        }
    }

    /// How loud `id` plays in calls (1.0 as sent, 0 silent, up to 2.0). Remembered.
    pub fn set_volume(&self, id: &EndpointId, volume: f32) {
        let volume = volume.clamp(0.0, 2.0);
        self.update_stored(|s| {
            if (volume - 1.0).abs() < 0.01 {
                s.volumes.remove(id);
            } else {
                s.volumes.insert(*id, volume);
            }
        });
        if let CallSlot::InCall(GroupCall { audio: Some(audio), .. }) = &*self.0.call.lock().unwrap() {
            audio.set_volume(id, volume);
        }
    }

    fn volume_of(&self, id: &EndpointId) -> f32 {
        self.0.stored.lock().unwrap().volumes.get(id).copied().unwrap_or(1.0)
    }

    // ----- mic test -----

    /// Opens the mic and plays it back through the whole voice pipeline, so you hear
    /// yourself as friends would. Not during a call.
    pub fn start_mic_test(&self) -> Result<()> {
        if !matches!(*self.0.call.lock().unwrap(), CallSlot::Idle) {
            bail!("you're already in a call");
        }
        let mut test = self.0.mic_test.lock().unwrap();
        if test.is_none() {
            let call = self.open_call_audio()?.context("this copy of nevar has no sound")?;
            call.set_loopback(true);
            *test = Some(call);
        }
        drop(test);
        self.changed();
        Ok(())
    }

    pub fn stop_mic_test(&self) {
        if self.0.mic_test.lock().unwrap().take().is_some() {
            self.changed();
        }
    }

    pub fn mic_test(&self) -> Option<MicTestView> {
        let test = self.0.mic_test.lock().unwrap();
        let s = test.as_ref()?.stats();
        Some(MicTestView { level: s.mic_level, transmitting: s.transmitting })
    }

    /// Mute and deafen are per-session toggles, not saved settings.
    pub fn set_muted(&self, muted: bool) {
        self.0.controls.set_muted(muted);
        // Touching the mic ourselves ends the host's silencing. If we turned it back on,
        // tell the host so they stop showing us as silenced.
        let silenced_in = self.0.silenced_in.lock().unwrap().take();
        if let Some(call) = silenced_in
            && !muted
        {
            let host = match &*self.0.call.lock().unwrap() {
                CallSlot::InCall(g) if g.id == call => g.host,
                _ => None,
            };
            if let Some(host) = host {
                self.send(&host, Control::Silence { call, on: false });
            }
        }
        self.changed();
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.0.controls.set_deafened(deafened);
        self.changed();
    }

    // ----- music sharing -----

    /// Apps making sound that could be shared.
    pub fn music_apps(&self) -> Result<Vec<AudioApp>> {
        app_capture::list_apps()
    }

    /// Shares the sound of the app with process `pid` with everyone in the call,
    /// replacing anything shared before.
    pub fn share_app(&self, pid: u32) -> Result<()> {
        let app = app_capture::list_apps()?
            .into_iter()
            .find(|a| a.pid == pid)
            .context("that app isn't making sound anymore")?;
        let feed = self.music_feed()?;
        let capture = AppCapture::start(&app, feed)?;
        self.set_sharing(Sharing { name: app.name, _source: SharingSource::App(capture) })
    }

    /// Shares music made by `next`, called for every 20 ms of it. For the test bot.
    pub fn share_generated(&self, name: &str, mut next: impl FnMut() -> StereoFrame + Send + 'static) -> Result<()> {
        let feed = self.music_feed()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new().name("music-generator".into()).spawn(move || {
            let tick = Duration::from_millis(20);
            let mut due = Instant::now();
            while !stopped.load(Ordering::Relaxed) && feed.send(next()).is_ok() {
                due += tick;
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
        })?;
        self.set_sharing(Sharing { name: name.to_string(), _source: SharingSource::Generated(Generator(stop)) })
    }

    pub fn stop_sharing(&self) {
        let stopped = match &mut *self.0.call.lock().unwrap() {
            CallSlot::InCall(g) => g.music.take(),
            _ => None,
        };
        if stopped.is_some() {
            self.changed();
        }
    }

    /// Where to send music for the call we're talking in.
    fn music_feed(&self) -> Result<crate::voice::MusicFeed> {
        match &*self.0.call.lock().unwrap() {
            CallSlot::InCall(GroupCall { audio: Some(audio), .. }) => audio.share_music(),
            _ => bail!("music can only be shared during a call"),
        }
    }

    fn set_sharing(&self, sharing: Sharing) -> Result<()> {
        match &mut *self.0.call.lock().unwrap() {
            CallSlot::InCall(g) if g.audio.is_some() => g.music = Some(sharing),
            _ => bail!("music can only be shared during a call"),
        }
        self.changed();
        Ok(())
    }

    pub fn muted(&self) -> bool {
        self.0.controls.muted()
    }

    pub fn deafened(&self) -> bool {
        self.0.controls.deafened()
    }

    pub fn settings(&self) -> Settings {
        self.0.stored.lock().unwrap().settings.clone()
    }

    fn apply_settings(&self, s: &Settings) {
        let c = &self.0.controls;
        c.set_mode(s.mode.into());
        c.set_noise_suppression(s.noise_suppression);
        c.set_echo_cancellation(s.echo_cancellation);
        c.set_auto_gain(s.auto_gain);
        c.set_output_volume(s.output_volume);
        c.set_music_volume(s.music_volume);
        self.0.ptt.set_key(s.push_to_talk_key);
    }

    // ----- friends -----

    /// Sends a friend request to the owner of `code` (or accepts theirs, if they asked first).
    pub fn add_friend(&self, code: &str) -> Result<()> {
        let id = EndpointId::from_str(code.trim()).map_err(|_| anyhow::anyhow!("that doesn't look like a friend code"))?;
        if id == self.0.node.id() {
            bail!("that's your own code");
        }
        let current = self.contact_state(&id);
        match current {
            Some(ContactState::Friend) => bail!("you're already friends"),
            Some(ContactState::Incoming) => return self.accept_request(&id),
            _ => {}
        }
        self.update_stored(|s| {
            let name = s.contacts.get(&id).map_or_else(|| id.fmt_short().to_string(), |c| c.name.clone());
            s.contacts.insert(id, Contact { name, state: ContactState::Outgoing });
        });
        self.0.guests.lock().unwrap().remove(&id);
        self.send_hello(id);
        self.0.rt.spawn(self.clone().dial(id));
        Ok(())
    }

    pub fn accept_request(&self, id: &EndpointId) -> Result<()> {
        if self.contact_state(id) != Some(ContactState::Incoming) {
            bail!("no friend request from them");
        }
        self.set_contact_state(*id, Some(ContactState::Friend));
        self.send_hello(*id);
        self.0.rt.spawn(self.clone().dial(*id));
        Ok(())
    }

    pub fn decline_request(&self, id: &EndpointId) -> Result<()> {
        if self.contact_state(id) != Some(ContactState::Incoming) {
            bail!("no friend request from them");
        }
        self.set_contact_state(*id, Some(ContactState::Declined));
        self.send_hello(*id);
        self.drop_peer(id, CLOSE_NOT_FRIENDS);
        Ok(())
    }

    /// Removes a friend or cancels a request we sent, along with our messages with them.
    pub fn remove_contact(&self, id: &EndpointId) {
        self.leave_with(id);
        self.update_history(|h| h.chats.remove(id).is_some());
        self.set_contact_state(*id, None);
        self.send_hello(*id);
        self.drop_peer(id, CLOSE_NOT_FRIENDS);
    }

    fn contact_state(&self, id: &EndpointId) -> Option<ContactState> {
        self.0.stored.lock().unwrap().contacts.get(id).map(|c| c.state)
    }

    fn set_contact_state(&self, id: EndpointId, state: Option<ContactState>) {
        self.update_stored(|s| match state {
            Some(state) => {
                let name = s.contacts.get(&id).map_or_else(|| id.fmt_short().to_string(), |c| c.name.clone());
                s.contacts.insert(id, Contact { name, state });
            }
            None => {
                s.contacts.remove(&id);
            }
        });
    }

    /// Adjusts my view of the relationship to what they just told me.
    fn reconcile(&self, id: EndpointId, name: String, theirs: Relation, their_call: Option<CallId>) {
        use ContactState::*;
        let mine = self.contact_state(&id);
        debug!(peer = %id.fmt_short(), ?mine, ?theirs, ?their_call, "reconcile");

        let (new_state, mut keep_connection) = match (mine, theirs) {
            (Some(Friend), Relation::Friend | Relation::Requesting) => (Some(Friend), true),
            (Some(Outgoing), Relation::Friend | Relation::Requesting) => (Some(Friend), true),
            (Some(Outgoing), Relation::None) => (Some(Outgoing), true),
            (Some(Incoming) | None, Relation::Requesting) => (Some(Incoming), true),
            (Some(Declined), _) => (Some(Declined), false),
            // They removed or declined me, or withdrew their request.
            (Some(Friend | Outgoing | Incoming), _) => (None, false),
            (None, _) => (None, false),
        };

        if let Some(state) = new_state {
            let name = name.clone();
            self.update_stored(|s| {
                s.contacts.insert(id, Contact { name, state });
            });
        } else if mine.is_some() {
            self.set_contact_state(id, None);
        }

        // In a room with us: stay connected whatever else we are to each other.
        if self.shares_room(&id) {
            if new_state.is_none() {
                let known = self.0.stored.lock().unwrap().names.get(&id) == Some(&name);
                if !known {
                    let name = name.clone();
                    self.update_stored(|s| {
                        s.names.insert(id, name);
                    });
                }
            }
            keep_connection = true;
        }
        // Someone in our call who isn't a friend: keep talking for the length of the call.
        if !keep_connection && new_state.is_none() && self.is_call_guest(&id, their_call) {
            self.0.guests.lock().unwrap().insert(id, name.clone());
            keep_connection = true;
        }

        if new_state.map(ContactState::relation) != mine.map(ContactState::relation) {
            self.send_hello(id);
        }
        if mine == Some(Outgoing) && new_state == Some(Friend) {
            self.notice(Notice::FriendAccepted { name: name.clone() });
        }
        if new_state == Some(Incoming) && mine != Some(Incoming) {
            self.notice(Notice::FriendRequest { name: self.display_name(&id) });
        }
        if !keep_connection {
            self.leave_with(&id);
            self.drop_peer(&id, CLOSE_NOT_FRIENDS);
        }
    }

    /// Whether `id` belongs in the call we're in, either because we know them as a
    /// member or because they say they're in it too.
    fn is_call_guest(&self, id: &EndpointId, their_call: Option<CallId>) -> bool {
        let slot = self.0.call.lock().unwrap();
        slot.involves(id) || (their_call.is_some() && their_call == slot.call_id())
    }

    // ----- messages -----

    /// Sends a text message to a friend: now if they're online, else when you both are.
    pub fn send_message(&self, to: &EndpointId, text: &str) -> Result<()> {
        if self.contact_state(to) != Some(ContactState::Friend) {
            bail!("you can only message friends");
        }
        let Some(text) = chat::clean_text(text) else { bail!("message is empty") };
        self.write_to(to, text, None);
        Ok(())
    }

    /// Writes a message into our history, waiting, and sends it if they're here.
    fn write_to(&self, to: &EndpointId, text: String, file: Option<Attachment>) {
        let mut message = None;
        self.update_history(|h| {
            message = Some(h.write(*to, new_call_id(), text, unix_ms(SystemTime::now()), file));
            true
        });
        if let Some(m) = message {
            self.send(to, dm(m));
        }
    }

    /// They told us how far they've got with ours. On connecting (`resend`), send what they're missing.
    fn on_dm_progress(&self, from: EndpointId, upto: u64, resend: bool) {
        if self.contact_state(&from) != Some(ContactState::Friend) {
            return;
        }
        self.update_history(|h| h.delivered(&from, upto));
        if resend {
            let missing = self.0.history.lock().unwrap().undelivered(&from);
            for m in missing.into_iter().filter(|m| m.seq > upto) {
                self.send(&from, dm(m));
            }
        }
    }

    /// Our messages with `with`, oldest first.
    pub fn messages(&self, with: &EndpointId) -> Vec<MessageView> {
        let messages: Vec<(Message, bool)> = {
            let history = self.0.history.lock().unwrap();
            let Some(chat) = history.chats.get(with) else { return Vec::new() };
            chat.messages.iter().map(|m| (m.clone(), history.is_waiting(with, m))).collect()
        };
        messages
            .into_iter()
            .map(|(m, waiting)| MessageView {
                key: format!("{}{}", if m.from_me { "m" } else { "t" }, m.id),
                from_me: m.from_me,
                waiting,
                file: m.file.as_ref().map(|f| self.file_view(f)),
                text: m.text,
                at_ms: m.at_ms,
            })
            .collect()
    }

    /// The chat with `with` is open: nothing in it is unread anymore.
    pub fn mark_read(&self, with: &EndpointId) {
        self.update_history(|h| h.mark_read(with));
    }

    /// One of their messages. `seq` 0 is the old unnumbered kind; `at_ms` is when they wrote it.
    fn on_chat(&self, from: EndpointId, seq: u64, id: u64, at_ms: u64, text: String, file: Option<Attachment>) {
        if self.contact_state(&from) != Some(ContactState::Friend) {
            return;
        }
        if file.as_ref().is_some_and(|f| !f.is_sane()) {
            return;
        }
        let text = match (chat::clean_text(&text), &file) {
            (Some(text), _) => text,
            (None, Some(_)) => String::new(),
            (None, None) => return,
        };
        if let Some(file) = &file {
            self.maybe_fetch(file, vec![from]);
        }
        let shown = match &file {
            Some(f) if text.is_empty() => f.name.clone(),
            _ => text.clone(),
        };
        // Their clock may be off; never put a message in the future.
        let now = unix_ms(SystemTime::now());
        let at_ms = if at_ms == 0 { now } else { at_ms.min(now) };
        let message = Message { id, seq, from_me: false, text, at_ms, file };
        let mut is_new = false;
        self.update_history(|h| {
            is_new = h.receive(from, message);
            is_new
        });
        if seq > 0 {
            let upto = self.0.history.lock().unwrap().received(&from);
            self.send(&from, Control::DmAck { upto });
        }
        // A pile that waited for us comes all at once: one notice for it, not one each.
        let quiet = {
            let mut last = self.0.last_dm_notice.lock().unwrap();
            let quiet = last.get(&from).is_some_and(|t| t.elapsed() < Duration::from_secs(2));
            last.insert(from, Instant::now());
            quiet
        };
        if is_new && !quiet {
            self.notice(Notice::Message { from: from.to_string(), name: self.display_name(&from), text: shown });
        }
    }

    /// Changes the message history and saves it, if `f` says something changed.
    fn update_history(&self, f: impl FnOnce(&mut History) -> bool) {
        let snapshot = {
            let mut history = self.0.history.lock().unwrap();
            if !f(&mut history) {
                return;
            }
            history.clone()
        };
        if let Err(e) = self.0.history_store.save(&snapshot) {
            warn!("saving messages failed: {e:#}");
        }
        self.changed();
    }

    // ----- rooms -----

    /// Creates a room and invites `invite` (our friends) into it.
    pub fn create_room(&self, name: &str, invite: &[EndpointId]) -> Result<RoomId> {
        let Some(name) = rooms::clean_room_name(name) else { bail!("room name can't be empty") };
        let room = new_call_id();
        self.change_room(room, Change::Create { name })?;
        for who in invite {
            if let Err(e) = self.invite_to_room(room, who) {
                warn!("couldn't invite into a new room: {e:#}");
            }
        }
        Ok(room)
    }

    /// As owner or moderator: invites a friend. They're in once they accept.
    pub fn invite_to_room(&self, room: RoomId, who: &EndpointId) -> Result<()> {
        if self.contact_state(who) != Some(ContactState::Friend) {
            bail!("you can only invite friends");
        }
        let name = self.display_name(who);
        self.change_room(room, Change::Invite { who: *who, name })
    }

    pub fn answer_room_invite(&self, room: RoomId, accept: bool) -> Result<()> {
        self.change_room(room, if accept { Change::Accept } else { Change::Leave })
    }

    /// As owner or moderator: takes `who` out of the room (not just its voice).
    pub fn remove_from_room(&self, room: RoomId, who: &EndpointId) -> Result<()> {
        self.change_room(room, Change::Remove { who: *who })
    }

    /// As owner: makes a member a moderator, or a plain member again.
    pub fn set_moderator(&self, room: RoomId, who: &EndpointId, on: bool) -> Result<()> {
        self.change_room(room, Change::Moderator { who: *who, on })
    }

    pub fn rename_room(&self, room: RoomId, name: &str) -> Result<()> {
        let Some(name) = rooms::clean_room_name(name) else { bail!("room name can't be empty") };
        self.change_room(room, Change::Rename { name })
    }

    /// Leaves the room for good; someone who manages it can invite us back.
    pub fn leave_room(&self, room: RoomId) -> Result<()> {
        self.change_room(room, Change::Leave)
    }

    /// As owner: deletes the room for everyone.
    pub fn delete_room(&self, room: RoomId) -> Result<()> {
        self.change_room(room, Change::Delete)
    }

    /// Whether to get a notification when someone goes into `room` while we're not in it.
    pub fn set_room_notify(&self, room: RoomId, on: bool) {
        self.update_stored(|s| {
            if on {
                s.rooms.notify.insert(room);
            } else {
                s.rooms.notify.remove(&room);
            }
        });
    }

    /// Goes into the room's voice, talking with whoever is there. Leave with [`Service::hang_up`].
    pub fn join_room(&self, room: RoomId) -> Result<()> {
        let me = self.0.node.id();
        let Some(state) = self.room_state(room).filter(|r| r.is_member(&me)) else { bail!("you're not in that room") };
        let here: Vec<EndpointId> = {
            let peers = self.0.peers.lock().unwrap();
            state.members.keys().filter(|id| peers.get(*id).is_some_and(|p| p.call == Some(room))).copied().collect()
        };
        if here.len() >= MAX_ROOM_VOICES {
            bail!("the room is full");
        }
        {
            let mut slot = self.0.call.lock().unwrap();
            match &*slot {
                CallSlot::InCall(g) if g.id == room => return Ok(()),
                CallSlot::Idle => {}
                _ => bail!("leave the call you're in first"),
            }
            let mut g = GroupCall::new(room, me, None);
            g.room = Some(room);
            *slot = CallSlot::InCall(g);
        }
        // Telling everyone where we are is what lets the others in the room find us too.
        self.broadcast_hello();
        for id in here {
            self.reach(room, id);
        }
        self.changed();
        Ok(())
    }

    /// Rooms we own or moderate.
    fn managed_rooms(&self) -> HashSet<RoomId> {
        let me = self.0.node.id();
        self.0.stored.lock().unwrap().rooms.states().filter(|r| r.manages(&me)).map(|r| r.id).collect()
    }

    fn room_state(&self, room: RoomId) -> Option<RoomState> {
        self.0.stored.lock().unwrap().rooms.state(room)
    }

    /// Whether we're both members of some room.
    fn shares_room(&self, id: &EndpointId) -> bool {
        let me = self.0.node.id();
        self.0.stored.lock().unwrap().rooms.states().any(|r| r.is_member(&me) && r.is_member(id))
    }

    /// Everyone in a room with us, for keeping connections open.
    fn roommates(&self) -> HashSet<EndpointId> {
        let me = self.0.node.id();
        let stored = self.0.stored.lock().unwrap();
        stored
            .rooms
            .states()
            .filter(|r| r.is_member(&me))
            .flat_map(|r| r.members.into_keys())
            .filter(|id| *id != me)
            .collect()
    }

    /// Makes a change of our own to a room, saves it and tells everyone it concerns.
    fn change_room(&self, room: RoomId, change: Change) -> Result<()> {
        let me = self.0.node.id();
        let mut before = None;
        let mut op = None;
        self.update_stored(|s| {
            before = s.rooms.state(room);
            op = s.rooms.change(&self.0.key, room, change);
        });
        let Some(op) = op else { bail!("you can't do that in this room") };
        // Someone new to the room needs all of it, not just this change.
        let newcomer = match &op.change {
            Change::Invite { who, .. } => Some(*who),
            _ => None,
        };
        self.spread_room_ops(&[op], newcomer);
        if let Some(who) = newcomer {
            self.send_rooms(who);
        }
        self.after_room_change(room, before, &me);
        Ok(())
    }

    /// Sends room changes to everyone connected whom the room concerns, except `except`.
    fn spread_room_ops(&self, ops: &[Op], except: Option<EndpointId>) {
        let me = self.0.node.id();
        let rooms: HashSet<RoomId> = ops.iter().map(|o| o.room).collect();
        let concerned: HashSet<EndpointId> = {
            let stored = self.0.stored.lock().unwrap();
            rooms.iter().filter_map(|r| stored.rooms.state(*r)).flat_map(|r| r.everyone).collect()
        };
        let connected: Vec<EndpointId> = self.0.peers.lock().unwrap().keys().copied().collect();
        for id in connected {
            if id != me && Some(id) != except && concerned.contains(&id) {
                for chunk in ops.chunks(ROOM_OPS_PER_MESSAGE) {
                    self.send(&id, Control::Rooms { ops: chunk.to_vec() });
                }
            }
        }
    }

    /// Sends a peer who just connected everything about the rooms they're part of.
    fn send_rooms(&self, to: EndpointId) {
        let ops: Vec<Op> = {
            let stored = self.0.stored.lock().unwrap();
            stored
                .rooms
                .logs
                .values()
                .filter(|log| log.state().is_some_and(|r| r.everyone.contains(&to)))
                .flat_map(|log| log.ops().iter().cloned())
                .collect()
        };
        for chunk in ops.chunks(ROOM_OPS_PER_MESSAGE) {
            self.send(&to, Control::Rooms { ops: chunk.to_vec() });
        }
    }

    fn on_room_ops(&self, from: EndpointId, ops: Vec<Op>) {
        let me = self.0.node.id();
        let mut before = HashMap::new();
        let fresh = {
            let mut stored = self.0.stored.lock().unwrap();
            for op in &ops {
                before.entry(op.room).or_insert_with(|| stored.rooms.state(op.room));
            }
            stored.rooms.merge(&me, ops)
        };
        // Most of the time it's all old news (we swap everything on connecting).
        if fresh.is_empty() {
            return;
        }
        self.update_stored(|_| {});
        // Pass them on, so people who weren't connected to the author hear too.
        self.spread_room_ops(&fresh, Some(from));
        let rooms: HashSet<RoomId> = fresh.iter().map(|o| o.room).collect();
        for room in rooms {
            self.after_room_change(room, before.remove(&room).flatten(), &me);
        }
    }

    /// Reacts to a room changing: tells the user what it means for them, leaves its voice
    /// if we're no longer in it, and reaches new members.
    fn after_room_change(&self, room: RoomId, before: Option<RoomState>, me: &EndpointId) {
        let Some(after) = self.room_state(room) else { return };
        let was_member = before.as_ref().is_some_and(|r| r.is_member(me));
        if let Some(before) = &before {
            self.note_comings_and_goings(before, &after);
        }
        // Just got in: catch up on what was said before we came.
        if !was_member && after.is_member(me) {
            let connected: Vec<EndpointId> = self.0.peers.lock().unwrap().keys().copied().collect();
            for id in connected.into_iter().filter(|id| after.is_member(id)) {
                self.ask_for_room_messages(id, &[room]);
            }
        }
        let was_invited = before.as_ref().is_some_and(|r| r.is_invited(me));
        if after.is_invited(me) && !was_invited {
            let by = after.invited.get(me).copied();
            let by = by.map_or_else(String::new, |by| self.display_name(&by));
            self.notice(Notice::RoomInvite { room: room.to_string(), name: after.name.clone(), by });
        }
        if was_member && !after.is_member(me) {
            if after.deleted {
                if after.owner != *me {
                    self.notice(Notice::RoomDeleted { name: after.name.clone() });
                }
            } else if !self.left_ourselves(room, me) {
                self.notice(Notice::RoomRemoved { name: after.name.clone() });
            }
            let in_it = self.0.call.lock().unwrap().group(room).is_some();
            if in_it {
                self.hang_up();
            }
        }
        // People no longer in the room also leave its voice.
        if let Some(before) = &before {
            for gone in before.members.keys().filter(|id| *id != me && !after.is_member(id)) {
                let in_voice = self.0.call.lock().unwrap().group(room).is_some_and(|g| g.involves(gone));
                if in_voice {
                    self.leave_with(gone);
                }
            }
        }
        // Newcomers: connect now instead of at the next dial round.
        if after.is_member(me) {
            let connected: HashSet<EndpointId> = self.0.peers.lock().unwrap().keys().copied().collect();
            for id in after.members.keys().filter(|id| *id != me && !connected.contains(*id)) {
                self.0.rt.spawn(self.clone().dial(*id));
            }
        }
        self.changed();
    }

    /// Whether the change that took us out of `room` was our own (leaving, or declining).
    fn left_ourselves(&self, room: RoomId, me: &EndpointId) -> bool {
        let stored = self.0.stored.lock().unwrap();
        let Some(log) = stored.rooms.logs.get(&room) else { return false };
        log.ops()
            .iter()
            .rev()
            .find(|o| match &o.change {
                Change::Leave => o.author == *me,
                Change::Remove { who } => who == me,
                _ => false,
            })
            .is_some_and(|o| o.author == *me && o.change == Change::Leave)
    }

    /// Someone told us where they are now (`Hello`). Reaches them if they came into
    /// the room we're in, or notifies us if we asked to hear about that room.
    fn on_whereabouts(&self, from: EndpointId, before: Option<CallId>, now: Option<CallId>) {
        if before == now {
            return;
        }
        let Some(room) = now else { return };
        let me = self.0.node.id();
        let Some(state) = self.room_state(room).filter(|r| r.is_member(&me) && r.is_member(&from)) else { return };
        let ours = self.0.call.lock().unwrap().group(room).map(|g| g.involves(&from));
        match ours {
            Some(false) => self.reach(room, from),
            Some(true) => {}
            None => {
                let notify = self.0.stored.lock().unwrap().rooms.notify.contains(&room);
                if notify {
                    self.notice(Notice::RoomEntered {
                        room: room.to_string(),
                        name: state.name,
                        who: self.display_name(&from),
                    });
                }
            }
        }
    }

    // ----- room chat -----

    /// Writes in a room's chat. Members who are online get it now, the rest from
    /// whoever has it when they come online.
    pub fn send_room_message(&self, room: RoomId, text: &str) -> Result<()> {
        let me = self.0.node.id();
        if !self.room_state(room).is_some_and(|r| r.is_member(&me)) {
            bail!("you're not in that room");
        }
        let Some(text) = chat::clean_text(text) else { bail!("message is empty") };
        self.write_in_room(room, text, None);
        Ok(())
    }

    fn write_in_room(&self, room: RoomId, text: String, file: Option<Attachment>) {
        let mut message = None;
        self.update_room_chats(|c| {
            message = Some(c.write(&self.0.key, room, unix_ms(SystemTime::now()), text, file));
            true
        });
        if let Some(message) = message {
            self.spread_room_messages(room, vec![message], None);
        }
    }

    /// A room's chat, oldest first.
    pub fn room_messages(&self, room: RoomId) -> Vec<RoomLineView> {
        let me = self.0.node.id();
        let lines: Vec<Line> = {
            let chats = self.0.room_chats.lock().unwrap();
            chats.rooms.get(&room).map(|c| c.lines.iter().cloned().collect()).unwrap_or_default()
        };
        lines
            .into_iter()
            .map(|line| match line {
                Line::Message(m) => RoomLineView {
                    key: format!("{}:{}", m.author.fmt_short(), m.seq),
                    kind: "message",
                    from_me: m.author == me,
                    author_id: m.author.to_string(),
                    author: if m.author == me { "Sen".into() } else { self.display_name(&m.author) },
                    file: m.file.as_ref().map(|f| self.file_view(f)),
                    text: m.text,
                    at_ms: m.at_ms,
                },
                Line::Happening { at_ms, what } => {
                    let (kind, who) = match what {
                        Happening::Joined { who } => ("joined", who),
                        Happening::Left { who } => ("left", who),
                        Happening::Removed { who } => ("removed", who),
                    };
                    RoomLineView {
                        key: format!("{kind}:{}:{at_ms}", who.fmt_short()),
                        kind,
                        from_me: who == me,
                        author_id: who.to_string(),
                        author: if who == me { "Sen".into() } else { self.display_name(&who) },
                        text: String::new(),
                        at_ms,
                        file: None,
                    }
                }
            })
            .collect()
    }

    /// The room's chat is open: nothing in it is unread anymore.
    pub fn mark_room_read(&self, room: RoomId) {
        self.update_room_chats(|c| c.mark_read(room));
    }

    /// Asks a roommate for whatever they have of our shared rooms' chats that we don't.
    fn ask_for_room_messages(&self, to: EndpointId, rooms: &[RoomId]) {
        for room in rooms {
            let have = {
                let chats = self.0.room_chats.lock().unwrap();
                chats.rooms.get(room).map(|c| c.summary()).unwrap_or_default()
            };
            self.send(&to, Control::RoomSync { room: *room, have });
        }
    }

    /// Rooms both we and `peer` are members of.
    fn shared_rooms(&self, peer: &EndpointId) -> Vec<RoomId> {
        let me = self.0.node.id();
        let stored = self.0.stored.lock().unwrap();
        stored.rooms.states().filter(|r| r.is_member(&me) && r.is_member(peer)).map(|r| r.id).collect()
    }

    fn on_room_sync(&self, from: EndpointId, room: RoomId, have: Vec<(EndpointId, u64)>) {
        let me = self.0.node.id();
        if !self.room_state(room).is_some_and(|r| r.is_member(&me) && r.is_member(&from)) {
            return;
        }
        let missing = {
            let chats = self.0.room_chats.lock().unwrap();
            chats.rooms.get(&room).map(|c| c.missing_for(&have)).unwrap_or_default()
        };
        for chunk in missing.chunks(ROOM_MESSAGES_PER_MESSAGE) {
            self.send(&from, Control::RoomMessages { messages: chunk.to_vec() });
        }
    }

    fn on_room_messages(&self, from: EndpointId, messages: Vec<RoomMessage>) {
        let me = self.0.node.id();
        let mut fresh: Vec<RoomMessage> = Vec::new();
        let mut states: HashMap<RoomId, Option<RoomState>> = HashMap::new();
        for mut message in messages {
            let state = states.entry(message.room).or_insert_with(|| self.room_state(message.room));
            // Only from members, about rooms we're in, and really written by who it says.
            let Some(state) = state.as_ref().filter(|r| r.is_member(&me)) else { continue };
            if !state.is_member(&message.author) || !message.is_authentic() {
                continue;
            }
            if message.file.as_ref().is_some_and(|f| !f.is_sane()) {
                continue;
            }
            let text = chat::clean_text(&message.text).unwrap_or_default();
            if text != message.text || (text.is_empty() && message.file.is_none()) {
                continue;
            }
            message.text = text;
            fresh.push(message);
        }
        if fresh.is_empty() {
            return;
        }
        let mut added = Vec::new();
        self.update_room_chats(|c| {
            for m in fresh {
                if c.receive(m.clone(), &me) {
                    added.push(m);
                }
            }
            !added.is_empty()
        });
        if added.is_empty() {
            return;
        }
        for m in &added {
            if let Some(file) = &m.file {
                let mut sources = vec![m.author, from];
                if let Some(state) = states.get(&m.room).and_then(|s| s.as_ref()) {
                    sources.extend(state.members.keys().filter(|id| **id != me && **id != m.author && **id != from));
                }
                sources.dedup();
                self.maybe_fetch(file, sources);
            }
        }
        // Tell the user about what was just said, not a backlog that came in on connecting.
        let now = unix_ms(SystemTime::now());
        let recent: Vec<&RoomMessage> =
            added.iter().filter(|m| m.author != me && now.saturating_sub(m.at_ms) < RECENT_MS).collect();
        for m in recent.iter().rev().take(3).rev() {
            let name = states.get(&m.room).and_then(|s| s.as_ref()).map_or_else(String::new, |s| s.name.clone());
            self.notice(Notice::RoomMessage {
                room: m.room.to_string(),
                name,
                who: self.display_name(&m.author),
                text: match &m.file {
                    Some(f) if m.text.is_empty() => f.name.clone(),
                    _ => m.text.clone(),
                },
            });
        }
        // Pass them on to anyone in the room the sender might not reach.
        let mut by_room: HashMap<RoomId, Vec<RoomMessage>> = HashMap::new();
        for m in added {
            by_room.entry(m.room).or_default().push(m);
        }
        for (room, messages) in by_room {
            self.spread_room_messages(room, messages, Some(from));
        }
    }

    /// Sends messages to every connected member of `room`, except `except`.
    fn spread_room_messages(&self, room: RoomId, messages: Vec<RoomMessage>, except: Option<EndpointId>) {
        let me = self.0.node.id();
        let Some(state) = self.room_state(room) else { return };
        let connected: Vec<EndpointId> = self.0.peers.lock().unwrap().keys().copied().collect();
        for id in connected {
            if id != me && Some(id) != except && state.is_member(&id) {
                for chunk in messages.chunks(ROOM_MESSAGES_PER_MESSAGE) {
                    self.send(&id, Control::RoomMessages { messages: chunk.to_vec() });
                }
            }
        }
    }

    /// Changes the room chats and saves them, if `f` says something changed.
    fn update_room_chats(&self, f: impl FnOnce(&mut RoomChats) -> bool) {
        let snapshot = {
            let mut chats = self.0.room_chats.lock().unwrap();
            if !f(&mut chats) {
                return;
            }
            chats.clone()
        };
        if let Err(e) = self.0.room_chat_store.save(&snapshot) {
            warn!("saving room messages failed: {e:#}");
        }
        self.changed();
    }

    /// Puts "came in", "left" and "was removed" lines in the room's chat.
    fn note_comings_and_goings(&self, before: &RoomState, after: &RoomState) {
        let now = unix_ms(SystemTime::now());
        let mut lines = Vec::new();
        for who in after.members.keys().filter(|id| !before.members.contains_key(*id)) {
            lines.push(Happening::Joined { who: *who });
        }
        for who in before.members.keys().filter(|id| !after.members.contains_key(*id)) {
            let left = self.last_departure_was_own(after.id, who);
            lines.push(if left { Happening::Left { who: *who } } else { Happening::Removed { who: *who } });
        }
        if lines.is_empty() || after.deleted {
            return;
        }
        self.update_room_chats(|c| {
            for what in lines {
                c.happened(after.id, now, what);
            }
            true
        });
    }

    /// Whether `who` left `room` themselves the last time they went out of it.
    fn last_departure_was_own(&self, room: RoomId, who: &EndpointId) -> bool {
        let stored = self.0.stored.lock().unwrap();
        let Some(log) = stored.rooms.logs.get(&room) else { return true };
        log.ops()
            .iter()
            .rev()
            .find(|o| match &o.change {
                Change::Leave => o.author == *who,
                Change::Remove { who: removed } => removed == who,
                _ => false,
            })
            .is_none_or(|o| matches!(o.change, Change::Leave))
    }

    // ----- files -----

    /// Copies a file into our shared folder and describes it for a message. Hashing a
    /// big file takes a moment, so it runs off the async threads.
    async fn import_file(&self, source: FileSource) -> Result<Attachment> {
        let files = self.0.files.clone();
        tokio::task::spawn_blocking(move || match source {
            FileSource::Path(path) => files.import(&path),
            FileSource::Bytes { name, bytes } => files.import_bytes(&name, &bytes),
        })
        .await?
    }

    /// Sends a file to a friend, with an optional line of text.
    pub async fn send_file(&self, to: &EndpointId, source: FileSource, text: &str) -> Result<()> {
        if self.contact_state(to) != Some(ContactState::Friend) {
            bail!("you can only message friends");
        }
        let file = self.import_file(source).await?;
        self.write_to(to, chat::clean_text(text).unwrap_or_default(), Some(file));
        Ok(())
    }

    /// Shares a file in a room's chat, with an optional line of text.
    pub async fn send_room_file(&self, room: RoomId, source: FileSource, text: &str) -> Result<()> {
        let me = self.0.node.id();
        if !self.room_state(room).is_some_and(|r| r.is_member(&me)) {
            bail!("you're not in that room");
        }
        let file = self.import_file(source).await?;
        self.write_in_room(room, chat::clean_text(text).unwrap_or_default(), Some(file));
        Ok(())
    }

    /// Fetches a file someone shared, from whoever might have it.
    pub fn download_file(&self, hash: &FileHash) -> Result<()> {
        let Some((file, sources)) = self.find_file(hash) else { bail!("no such file") };
        self.fetch_file(file, sources);
        Ok(())
    }

    /// Where a file we have is, to open it or show it in Explorer.
    pub fn file_path(&self, hash: &FileHash) -> Option<PathBuf> {
        self.0.files.path_of(hash)
    }

    /// The folder all shared files live in.
    pub fn files_dir(&self) -> PathBuf {
        self.0.files.dir().to_path_buf()
    }

    /// The message that carries `hash`, and who might have the file: whoever sent it first,
    /// then everyone else who could.
    fn find_file(&self, hash: &FileHash) -> Option<(Attachment, Vec<EndpointId>)> {
        let me = self.0.node.id();
        let in_room = {
            let chats = self.0.room_chats.lock().unwrap();
            chats.rooms.iter().find_map(|(room, chat)| {
                chat.lines.iter().find_map(|l| match l {
                    Line::Message(m) if m.file.as_ref().is_some_and(|f| f.hash == *hash) => {
                        Some((*room, m.author, m.file.clone().expect("checked")))
                    }
                    _ => None,
                })
            })
        };
        if let Some((room, author, file)) = in_room {
            let mut sources = vec![author];
            if let Some(state) = self.room_state(room) {
                sources.extend(state.members.keys().filter(|id| **id != author && **id != me));
            }
            return Some((file, sources));
        }
        let history = self.0.history.lock().unwrap();
        history.chats.iter().find_map(|(with, chat)| {
            chat.messages
                .iter()
                .find_map(|m| m.file.as_ref().filter(|f| f.hash == *hash))
                .map(|f| (f.clone(), vec![*with]))
        })
    }

    /// Starts fetching a file unless we have it or it's already on its way. Tries each
    /// source that's connected in turn, carrying on from what the last one sent.
    fn fetch_file(&self, file: Attachment, sources: Vec<EndpointId>) {
        if self.0.files.has(&file.hash) {
            return;
        }
        {
            let mut downloads = self.0.downloads.lock().unwrap();
            if downloads.get(&file.hash).is_some_and(|d| !d.failed) {
                return;
            }
            let done = self.0.files.partial_len(&file.hash);
            downloads.insert(file.hash, Download { done, failed: false });
        }
        self.changed();
        let service = self.clone();
        self.0.rt.spawn(async move {
            let _turn = service.0.download_slots.acquire().await;
            let hash = file.hash;
            let mut got = false;
            for source in sources {
                let Some(conn) = service.0.peers.lock().unwrap().get(&source).map(|p| p.conn.clone()) else { continue };
                let last_shown = Mutex::new(Instant::now());
                let progress = |done: u64| {
                    if let Some(d) = service.0.downloads.lock().unwrap().get_mut(&hash) {
                        d.done = done;
                    }
                    // A redraw a few times a second is plenty.
                    let mut last = last_shown.lock().unwrap();
                    if last.elapsed() >= Duration::from_millis(250) {
                        *last = Instant::now();
                        service.changed();
                    }
                };
                let result = async {
                    let (send, recv) = conn.open_bi().await?;
                    service.0.files.fetch(send, recv, &file, progress).await
                }
                .await;
                match result {
                    Ok(true) => {
                        got = true;
                        break;
                    }
                    Ok(false) => debug!(peer = %source.fmt_short(), "they don't have the file"),
                    Err(e) => debug!(peer = %source.fmt_short(), "fetching a file failed: {e:#}"),
                }
            }
            {
                let mut downloads = service.0.downloads.lock().unwrap();
                if got {
                    downloads.remove(&hash);
                } else if let Some(d) = downloads.get_mut(&hash) {
                    d.failed = true;
                }
            }
            if !got {
                warn!(file = %file.name, "nobody online had the file");
            }
            service.changed();
        });
    }

    /// Someone just connected: try again the files nobody we could reach had, if they might.
    fn retry_files_from(&self, peer: EndpointId) {
        let failed: Vec<FileHash> =
            self.0.downloads.lock().unwrap().iter().filter(|(_, d)| d.failed).map(|(h, _)| *h).collect();
        for hash in failed {
            if let Some((file, sources)) = self.find_file(&hash)
                && sources.contains(&peer)
            {
                self.fetch_file(file, sources);
            }
        }
    }

    /// Fetches a file that just turned up in a message, if it's the kind that comes by itself.
    fn maybe_fetch(&self, file: &Attachment, sources: Vec<EndpointId>) {
        if file.kind.auto(file.size) {
            self.fetch_file(file.clone(), sources);
        }
    }

    /// How a file looks in a chat right now.
    fn file_view(&self, file: &Attachment) -> FileView {
        let path = self.0.files.path_of(&file.hash);
        let download = self.0.downloads.lock().unwrap().get(&file.hash).cloned();
        let (state, done) = match (&path, download) {
            (Some(_), _) => ("ready", file.size),
            (None, Some(d)) if d.failed => ("failed", d.done),
            (None, Some(d)) => ("downloading", d.done),
            (None, None) => ("missing", 0),
        };
        FileView {
            hash: files::hex(&file.hash),
            name: file.name.clone(),
            size: file.size,
            kind: file.kind,
            preview: file.preview.clone(),
            width: file.dims.map(|d| d.0),
            height: file.dims.map(|d| d.1),
            state,
            done,
            path: path.map(|p| p.to_string_lossy().into_owned()),
        }
    }

    /// Hands files to peers who ask, on every stream they open after the control stream.
    async fn serve_files(self, conn: Connection) {
        while let Ok((send, recv)) = conn.accept_bi().await {
            let files = self.0.files.clone();
            self.0.rt.spawn(async move {
                if let Err(e) = files.serve(send, recv).await {
                    debug!("serving a file stopped: {e:#}");
                }
            });
        }
    }

    // ----- calls -----

    /// Rings a friend: starts a call, or adds them to the one we're in.
    pub fn call(&self, id: &EndpointId) -> Result<()> {
        if self.contact_state(id) != Some(ContactState::Friend) {
            bail!("you can only call friends");
        }
        if !self.0.peers.lock().unwrap().contains_key(id) {
            bail!("{} is offline", self.display_name(id));
        }
        let (call, members) = {
            let mut slot = self.0.call.lock().unwrap();
            if let CallSlot::Idle = &*slot {
                let me = self.0.node.id();
                *slot = CallSlot::InCall(GroupCall::new(new_call_id(), me, Some(me)));
            }
            let CallSlot::InCall(g) = &mut *slot else { bail!("answer or decline the incoming call first") };
            if g.involves(id) {
                bail!("{} is already in the call", self.display_name(id));
            }
            g.ringing.insert(*id, Instant::now());
            (g.id, g.members.clone())
        };
        let members = members.into_iter().map(|m| Member { id: m, name: self.display_name(&m) }).collect();
        // A ring to someone new also tells everyone else which call we're in.
        self.broadcast_hello();
        self.send(id, Control::Invite { call, members });
        self.changed();

        let (service, id) = (self.clone(), *id);
        self.0.rt.spawn(async move {
            tokio::time::sleep(RING_TIMEOUT).await;
            let (timed_out, over) = {
                let mut slot = service.0.call.lock().unwrap();
                match slot.group(call) {
                    Some(g) if g.ringing.get(&id).is_some_and(|t| t.elapsed() >= RING_TIMEOUT) => {
                        g.ringing.remove(&id);
                        (true, g.is_empty())
                    }
                    _ => (false, false),
                }
            };
            if timed_out {
                service.send(&id, Control::Leave { call });
                service.notice(Notice::NoAnswer { name: service.display_name(&id) });
                if over {
                    service.end_call(call);
                }
                service.changed();
            }
        });
        Ok(())
    }

    pub fn accept_call(&self) -> Result<()> {
        let me = self.0.node.id();
        // Rung into the voice of a room we're in: it's that room's, and lasts like one.
        let ringing = match &*self.0.call.lock().unwrap() {
            CallSlot::Ringing(r) => Some(r.call),
            _ => None,
        };
        let room = ringing.filter(|call| self.room_state(*call).is_some_and(|r| r.is_member(&me)));
        let (call, from, members) = {
            let mut slot = self.0.call.lock().unwrap();
            let CallSlot::Ringing(ring) = &*slot else { bail!("nobody is calling") };
            let (call, from) = (ring.call, ring.from);
            let members: Vec<_> = ring.members.iter().filter(|m| m.id != me && m.id != from).cloned().collect();
            // The host is whoever the members say it is, once they answer.
            let mut g = GroupCall::new(call, me, None);
            g.room = room.filter(|r| *r == call);
            g.connecting.extend(members.iter().map(|m| m.id));
            *slot = CallSlot::InCall(g);
            (call, from, members)
        };
        // Until they say hello themselves, call strangers by the names the caller gave.
        let strangers: Vec<_> = members.iter().filter(|m| self.contact_state(&m.id).is_none()).collect();
        self.0.guests.lock().unwrap().extend(strangers.into_iter().map(|m| (m.id, m.name.clone())));
        let members: Vec<_> = members.into_iter().map(|m| m.id).collect();
        self.broadcast_hello();
        self.send(&from, Control::Accept { call });
        self.admit(call, from)?;
        for member in members {
            self.reach(call, member);
        }
        Ok(())
    }

    pub fn decline_call(&self) {
        let ring = {
            let mut slot = self.0.call.lock().unwrap();
            match std::mem::replace(&mut *slot, CallSlot::Idle) {
                CallSlot::Ringing(r) => Some(r),
                other => {
                    *slot = other;
                    None
                }
            }
        };
        if let Some(r) = ring {
            self.send(&r.from, Control::Decline { call: r.call });
            self.changed();
        }
    }

    /// Leaves the call (telling everyone in it, and cancelling our rings), or declines a ring.
    pub fn hang_up(&self) {
        let left = {
            let mut slot = self.0.call.lock().unwrap();
            match std::mem::replace(&mut *slot, CallSlot::Idle) {
                CallSlot::InCall(g) => Some(g),
                CallSlot::Ringing(r) => {
                    *slot = CallSlot::Ringing(r);
                    None
                }
                CallSlot::Idle => None,
            }
        };
        let Some(g) = left else { return self.decline_call() };
        let everyone = g.members.iter().chain(g.ringing.keys()).chain(g.connecting.iter()).copied();
        for id in everyone.collect::<Vec<_>>() {
            self.send(&id, Control::Leave { call: g.id });
        }
        drop(g); // closes mic and speakers
        self.after_call();
        self.changed();
    }

    /// As the call's host: takes `id` out of it, for everyone. Anyone may ring them back in.
    pub fn remove_from_call(&self, id: &EndpointId) -> Result<()> {
        let managed = self.managed_rooms();
        let (call, everyone, ended) = {
            let mut slot = self.0.call.lock().unwrap();
            let g = self.hosted(&mut slot, &managed, id)?;
            let everyone: Vec<_> = g.members.iter().chain(g.connecting.iter()).copied().collect();
            g.remove(id);
            (g.id, everyone, g.is_empty())
        };
        for to in everyone {
            self.send(&to, Control::Remove { call, who: *id });
        }
        if ended {
            self.end_call(call);
        }
        self.changed();
        Ok(())
    }

    /// As the call's host: turns `id`'s mic off (`on`), or back on if we were the ones who
    /// turned it off. They can always turn it back on themselves.
    pub fn silence(&self, id: &EndpointId, on: bool) -> Result<()> {
        let managed = self.managed_rooms();
        let call = {
            let mut slot = self.0.call.lock().unwrap();
            let g = self.hosted(&mut slot, &managed, id)?;
            if on {
                g.silenced.insert(*id);
            } else {
                g.silenced.remove(id);
            }
            g.id
        };
        self.send(id, Control::Silence { call, on });
        self.changed();
        Ok(())
    }

    /// The call we host, if `id` is talking in it.
    fn hosted<'a>(
        &self,
        slot: &'a mut CallSlot,
        managed: &HashSet<RoomId>,
        id: &EndpointId,
    ) -> Result<&'a mut GroupCall> {
        let CallSlot::InCall(g) = slot else { bail!("not in a call") };
        let allowed = match g.room {
            Some(room) => managed.contains(&room),
            None => g.host == Some(self.0.node.id()),
        };
        if !allowed {
            bail!("only the one who started the call can do that");
        }
        if !g.members.contains(id) {
            bail!("{} isn't in the call", self.display_name(id));
        }
        Ok(g)
    }

    /// Adds `peer` to the call's audio, opening mic and speakers if they're the first.
    /// If that fails, we leave the call.
    fn admit(&self, call: CallId, peer: EndpointId) -> Result<()> {
        let Some(conn) = self.0.peers.lock().unwrap().get(&peer).map(|p| p.conn.clone()) else { return Ok(()) };
        let needs_audio = {
            let mut slot = self.0.call.lock().unwrap();
            let Some(g) = slot.group(call) else { return Ok(()) };
            g.ringing.remove(&peer);
            g.connecting.remove(&peer);
            if !g.members.contains(&peer) {
                g.members.push(peer);
            }
            g.since.get_or_insert_with(SystemTime::now);
            g.audio.is_none()
        };
        if needs_audio {
            // A call takes over the mic and speakers from a mic test.
            self.stop_mic_test();
            // Opening devices takes a moment; don't hold the lock for it.
            match self.open_call_audio() {
                Ok(None) => {}
                Ok(Some(audio)) => {
                    if let Some(g) = self.0.call.lock().unwrap().group(call) {
                        g.audio.get_or_insert(audio);
                    }
                }
                Err(e) => {
                    self.hang_up();
                    return Err(e);
                }
            }
        }
        let volume = self.volume_of(&peer);
        if let Some(g) = self.0.call.lock().unwrap().group(call)
            && let Some(audio) = &g.audio
        {
            // Call::add_peer spawns its receive task on the runtime.
            let _rt = self.0.rt.enter();
            match audio.add_peer(conn) {
                Ok(()) => audio.set_volume(&peer, volume),
                Err(e) => warn!(peer = %peer.fmt_short(), "couldn't add to the call: {e:#}"),
            }
        }
        self.screen_to_newcomer(call, peer);
        self.changed();
        Ok(())
    }

    /// Joins `member` of the call we just answered: right away if we're connected,
    /// otherwise once a connection comes up (see `attach`).
    fn reach(&self, call: CallId, member: EndpointId) {
        if member == self.0.node.id() {
            return;
        }
        let connected = self.0.peers.lock().unwrap().contains_key(&member);
        {
            let mut slot = self.0.call.lock().unwrap();
            let Some(g) = slot.group(call) else { return };
            if g.members.contains(&member) {
                return;
            }
            g.connecting.insert(member);
        }
        if connected {
            self.join(call, member);
            return;
        }
        self.0.rt.spawn(self.clone().dial(member));
        // Give up on a member we can't reach, so the call doesn't wait for them forever.
        let service = self.clone();
        self.0.rt.spawn(async move {
            tokio::time::sleep(JOIN_TIMEOUT).await;
            let (gave_up, over) = {
                let mut slot = service.0.call.lock().unwrap();
                match slot.group(call) {
                    Some(g) if g.connecting.contains(&member) => {
                        g.connecting.remove(&member);
                        (true, g.is_empty())
                    }
                    _ => (false, false),
                }
            };
            if gave_up {
                warn!(peer = %member.fmt_short(), "couldn't reach a call member");
                if over {
                    service.end_call(call);
                }
                service.changed();
            }
        });
    }

    fn join(&self, call: CallId, member: EndpointId) {
        self.send(&member, Control::Join { call });
        if let Err(e) = self.admit(call, member) {
            self.notice(Notice::Error { message: format!("{e:#}") });
        }
    }

    /// Takes `id` out of whatever call we share with them, quietly.
    fn leave_with(&self, id: &EndpointId) {
        let ended = {
            let mut slot = self.0.call.lock().unwrap();
            match &mut *slot {
                CallSlot::InCall(g) if g.involves(id) => {
                    g.remove(id);
                    g.is_empty().then_some(g.id)
                }
                CallSlot::Ringing(r) if r.from == *id => {
                    *slot = CallSlot::Idle;
                    None
                }
                _ => None,
            }
        };
        if let Some(call) = ended {
            self.end_call(call);
        }
        self.changed();
    }

    /// Ends `call` because nobody is left in it.
    fn end_call(&self, call: CallId) {
        {
            let mut slot = self.0.call.lock().unwrap();
            if slot.group(call).is_none() {
                return;
            }
            *slot = CallSlot::Idle;
        }
        self.after_call();
        self.changed();
    }

    /// Lets go of the people we only talked to because of the call.
    fn after_call(&self) {
        *self.0.silenced_in.lock().unwrap() = None;
        let guests: Vec<_> = self.0.guests.lock().unwrap().drain().map(|(id, _)| id).collect();
        for id in guests {
            if self.contact_state(&id).is_none() {
                self.drop_peer(&id, CLOSE_NOT_FRIENDS);
            }
        }
        self.broadcast_hello();
    }

    /// Re-opens audio devices mid-call, e.g. after the user picked another mic.
    fn restart_call_audio(&self) {
        let (call, members) = {
            let mut slot = self.0.call.lock().unwrap();
            let CallSlot::InCall(g) = &mut *slot else { return };
            if g.audio.is_none() {
                return;
            }
            // Drop the old streams before opening new ones.
            g.audio = None;
            (g.id, g.members.clone())
        };
        for member in members {
            if let Err(e) = self.admit(call, member) {
                self.notice(Notice::Error { message: format!("{e:#}") });
                return;
            }
        }
    }

    /// Sound for a call or mic test, from whatever this service uses. `None` without sound.
    fn open_call_audio(&self) -> Result<Option<Call>> {
        let controls = self.0.controls.clone();
        match &self.0.audio {
            AudioMode::Devices => Call::start(&self.audio_devices(), controls)
                .map(Some)
                .map_err(|e| e.context("couldn't open your mic or speakers")),
            AudioMode::Off => Ok(None),
            AudioMode::Virtual(source) => Call::start_virtual(source(), controls).map(Some),
        }
    }

    fn audio_devices(&self) -> AudioDevices {
        let s = &self.0.stored.lock().unwrap().settings;
        AudioDevices { mic: s.mic.clone(), speakers: s.speakers.clone() }
    }

    fn on_call_message(&self, from: EndpointId, msg: Control) {
        let me = self.0.node.id();
        // Read contacts before taking the call lock; `state()` locks them in the other order.
        let name = self.display_name(&from);
        let is_friend = self.contact_state(&from) == Some(ContactState::Friend);
        // If `call` is a room's voice: what `from` is in that room.
        let room_role = |call: CallId| self.room_state(call).map(|r| r.role(&from));
        match msg {
            Control::Invite { call, members } => {
                enum Answer {
                    Ring,
                    Busy,
                    /// We were ringing each other at the same time.
                    TakeTheirs,
                    Ignore,
                }
                let answer = {
                    let mut slot = self.0.call.lock().unwrap();
                    match &*slot {
                        CallSlot::Idle if is_friend => {
                            *slot = CallSlot::Ringing(Ring { call, from, members });
                            Answer::Ring
                        }
                        // Both rang each other: the call of whoever has the smaller ID wins,
                        // which both sides work out the same way.
                        CallSlot::InCall(g)
                            if g.members.is_empty()
                                && g.connecting.is_empty()
                                && g.ringing.len() == 1
                                && g.ringing.contains_key(&from) =>
                        {
                            if from < me {
                                *slot = CallSlot::Ringing(Ring { call, from, members });
                                Answer::TakeTheirs
                            } else {
                                Answer::Ignore
                            }
                        }
                        _ => Answer::Busy,
                    }
                };
                match answer {
                    Answer::Ring => self.changed(),
                    Answer::Busy => self.send(&from, Control::Decline { call }),
                    Answer::TakeTheirs => {
                        if let Err(e) = self.accept_call() {
                            self.notice(Notice::Error { message: format!("{e:#}") });
                        }
                    }
                    Answer::Ignore => {}
                }
            }
            Control::Accept { call } => {
                let others = {
                    let mut slot = self.0.call.lock().unwrap();
                    match slot.group(call) {
                        Some(g) if g.ringing.contains_key(&from) => Some((g.others(&from), g.host, g.room.is_some())),
                        _ => None,
                    }
                };
                if let Some((others, host, room)) = others {
                    // In a room, the others only let in members and people they've heard of:
                    // tell them about this guest, so they reach out too.
                    if room {
                        for other in &others {
                            self.send(other, Control::Members { call, members: vec![from] });
                        }
                    }
                    if let Err(e) = self.admit(call, from) {
                        self.notice(Notice::Error { message: format!("{e:#}") });
                        return;
                    }
                    // They join the others themselves; tell them who's here now, and who runs it.
                    self.send(&from, Control::Members { call, members: others });
                    if let Some(host) = host {
                        self.send(&from, Control::Host { call, host });
                    }
                }
            }
            Control::Decline { call } => {
                let over = {
                    let mut slot = self.0.call.lock().unwrap();
                    match slot.group(call) {
                        Some(g) if g.ringing.contains_key(&from) => {
                            g.ringing.remove(&from);
                            Some(g.is_empty())
                        }
                        _ => None,
                    }
                };
                if let Some(over) = over {
                    self.notice(Notice::CallDeclined { name });
                    if over {
                        self.end_call(call);
                    }
                    self.changed();
                }
            }
            Control::Join { call } => {
                let member = room_role(call).flatten().is_some();
                let in_call = self
                    .0
                    .call
                    .lock()
                    .unwrap()
                    .group(call)
                    // A room's voice is for its members, and guests someone in it rang in.
                    .filter(|g| g.room.is_none() || member || g.involves(&from))
                    .map(|g| (g.others(&from), g.host));
                match in_call {
                    Some((others, host)) => {
                        if let Err(e) = self.admit(call, from) {
                            self.notice(Notice::Error { message: format!("{e:#}") });
                            return;
                        }
                        self.send(&from, Control::Members { call, members: others });
                        if let Some(host) = host {
                            self.send(&from, Control::Host { call, host });
                        }
                    }
                    // We already left: don't wait for us.
                    None => self.send(&from, Control::Leave { call }),
                }
            }
            Control::Members { call, members } => {
                let missing: Vec<_> = {
                    let mut slot = self.0.call.lock().unwrap();
                    let Some(g) = slot.group(call) else { return };
                    members.into_iter().filter(|m| *m != me && !g.involves(m)).collect()
                };
                for member in missing {
                    self.reach(call, member);
                }
            }
            Control::Leave { call } => {
                let (ended, missed) = {
                    let mut slot = self.0.call.lock().unwrap();
                    match &mut *slot {
                        CallSlot::InCall(g) if g.id == call => {
                            g.remove(&from);
                            (g.is_empty(), false)
                        }
                        CallSlot::Ringing(r) if r.call == call && r.from == from => {
                            *slot = CallSlot::Idle;
                            (false, true)
                        }
                        CallSlot::Ringing(r) if r.call == call => {
                            r.members.retain(|m| m.id != from);
                            (false, false)
                        }
                        _ => return,
                    }
                };
                if missed {
                    self.notice(Notice::MissedCall { name });
                }
                if ended {
                    self.end_call(call);
                }
                self.changed();
            }
            Control::Host { call, host } => {
                if let Some(g) = self.0.call.lock().unwrap().group(call) {
                    g.host = Some(host);
                }
                self.changed();
            }
            Control::Remove { call, who } => {
                enum Outcome {
                    Us,
                    Other { ended: bool },
                }
                let manages = matches!(room_role(call), Some(Some(Role::Owner | Role::Moderator)));
                let outcome = {
                    let mut slot = self.0.call.lock().unwrap();
                    let Some(g) = slot.group(call) else { return };
                    // Only the host may do this, or in a room, whoever manages it.
                    if if g.room.is_some() { !manages } else { g.host != Some(from) } {
                        return;
                    }
                    if who == me {
                        Outcome::Us
                    } else {
                        g.remove(&who);
                        Outcome::Other { ended: g.is_empty() }
                    }
                };
                match outcome {
                    Outcome::Us => {
                        self.hang_up();
                        self.notice(Notice::Removed { name });
                    }
                    Outcome::Other { ended } => {
                        if ended {
                            self.end_call(call);
                        }
                        self.changed();
                    }
                }
            }
            Control::Silence { call, on } => {
                let manages = matches!(room_role(call), Some(Some(Role::Owner | Role::Moderator)));
                let we_manage = self.managed_rooms().contains(&call);
                let (from_host, we_host) = {
                    let mut slot = self.0.call.lock().unwrap();
                    let Some(g) = slot.group(call) else { return };
                    let (from_host, we_host) = match g.room {
                        Some(_) => (manages, we_manage),
                        None => (g.host == Some(from), g.host == Some(me)),
                    };
                    if we_host && !on {
                        // A member we silenced turned their mic back on.
                        g.silenced.remove(&from);
                    }
                    (from_host, we_host)
                };
                if from_host {
                    let mut silenced_in = self.0.silenced_in.lock().unwrap();
                    if on {
                        self.0.controls.set_muted(true);
                        *silenced_in = Some(call);
                        drop(silenced_in);
                        self.notice(Notice::Silenced { name });
                    } else if *silenced_in == Some(call) {
                        // Only undo what the host did: never turn on a mic we turned off ourselves.
                        self.0.controls.set_muted(false);
                        *silenced_in = None;
                        drop(silenced_in);
                        self.notice(Notice::Unsilenced { name });
                    }
                }
                if from_host || we_host {
                    self.changed();
                }
            }
            Control::Hello { .. }
            | Control::Chat { .. }
            | Control::Rooms { .. }
            | Control::RoomSync { .. }
            | Control::RoomMessages { .. }
            | Control::ChatFile { .. }
            | Control::Dm { .. }
            | Control::DmSync { .. }
            | Control::DmAck { .. }
            | Control::Activity { .. }
            | Control::Screen { .. }
            | Control::Watch { .. }
            | Control::Keyframe { .. } => {
                unreachable!("handled by on_message")
            }
        }
    }

    // ----- connections -----

    async fn accept_loop(self) {
        while let Some(incoming) = self.0.node.accept().await {
            let service = self.clone();
            self.0.rt.spawn(async move {
                let conn = match incoming {
                    Ok(conn) => conn,
                    Err(e) => return debug!("incoming connection failed: {e:#}"),
                };
                if conn.alpn() == crate::node::OLD_ALPN {
                    info!(peer = %conn.remote_id().fmt_short(), "an older nevar called; they need to update");
                    service.0.outdated.lock().unwrap().insert(conn.remote_id());
                    conn.close(CLOSE_OUTDATED.into(), b"update nevar");
                    return service.changed();
                }
                match conn.accept_bi().await {
                    Ok((send, recv)) => service.attach(conn, send, recv),
                    Err(e) => debug!("no control stream: {e}"),
                }
            });
        }
    }

    async fn dial_loop(self) {
        let mut ticker = tokio::time::interval(DIAL_INTERVAL);
        loop {
            ticker.tick().await;
            let roommates = self.roommates();
            let wanted: Vec<EndpointId> = {
                let stored = self.0.stored.lock().unwrap();
                let peers = self.0.peers.lock().unwrap();
                stored
                    .contacts
                    .iter()
                    .filter(|(_, c)| matches!(c.state, ContactState::Friend | ContactState::Outgoing))
                    .map(|(id, _)| *id)
                    .chain(roommates)
                    .filter(|id| !peers.contains_key(id))
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect()
            };
            for id in wanted {
                self.0.rt.spawn(self.clone().dial(id));
            }
        }
    }

    async fn dial(self, id: EndpointId) {
        if !self.0.dialing.lock().unwrap().insert(id) || self.0.peers.lock().unwrap().contains_key(&id) {
            return;
        }
        let result = tokio::time::timeout(DIAL_TIMEOUT, async {
            let conn = self.0.node.connect(id).await?;
            let (send, recv) = conn.open_bi().await?;
            anyhow::Ok((conn, send, recv))
        })
        .await;
        self.0.dialing.lock().unwrap().remove(&id);
        match result {
            Ok(Ok((conn, send, recv))) => self.attach(conn, send, recv),
            Ok(Err(e)) => debug!(peer = %id.fmt_short(), "dial failed: {e:#}"),
            Err(_) => debug!(peer = %id.fmt_short(), "dial timed out"),
        }
    }

    /// Takes over a fresh connection: says hello and starts reading and writing control messages.
    fn attach(&self, conn: Connection, send: SendStream, recv: RecvStream) {
        let me = self.0.node.id();
        let peer = conn.remote_id();
        let (tx, rx) = mpsc::unbounded_channel();

        // Both sides may dial at once. Keep the connection dialed by the smaller ID;
        // both ends compute the same answer.
        let dialer = |c: &Connection| if c.side() == Side::Client { me } else { peer };
        let preferred = me.min(peer);
        {
            let mut peers = self.0.peers.lock().unwrap();
            if let Some(existing) = peers.get(&peer) {
                if dialer(&existing.conn) == preferred || dialer(&conn) != preferred {
                    conn.close(CLOSE_DUPLICATE.into(), b"duplicate");
                    return;
                }
                existing.conn.close(CLOSE_DUPLICATE.into(), b"duplicate");
            }
            let writer = self.0.rt.spawn(write_loop(send, rx));
            let reader = self.0.rt.spawn(self.clone().read_loop(peer, conn.stable_id(), recv));
            let server = self.0.rt.spawn(self.clone().serve_files(conn.clone()));
            let video = self.receive_video(peer, conn.clone());
            peers.insert(peer, Peer { conn: conn.clone(), call: None, playing: None, tx, tasks: [writer, reader, server, video] });
        }
        info!(peer = %peer.fmt_short(), "connected");
        self.0.outdated.lock().unwrap().remove(&peer);
        self.send_hello(peer);
        if let Some(game) = self.shown_playing() {
            self.send(&peer, Control::Activity { game: Some(game) });
        }
        self.send_rooms(peer);
        let shared = self.shared_rooms(&peer);
        self.ask_for_room_messages(peer, &shared);
        if self.contact_state(&peer) == Some(ContactState::Friend) {
            let upto = self.0.history.lock().unwrap().received(&peer);
            self.send(&peer, Control::DmSync { upto });
        }
        self.retry_files_from(peer);

        // A call member we were waiting to reach.
        let waiting = {
            let mut slot = self.0.call.lock().unwrap();
            match &mut *slot {
                CallSlot::InCall(g) if g.connecting.contains(&peer) => Some(g.id),
                _ => None,
            }
        };
        if let Some(call) = waiting {
            self.join(call, peer);
        }
        self.changed();
    }

    async fn read_loop(self, peer: EndpointId, conn_id: usize, mut recv: RecvStream) {
        loop {
            match control::read(&mut recv).await {
                Ok(Some(msg)) => self.on_message(peer, msg),
                Ok(None) => debug!(peer = %peer.fmt_short(), "skipped a message we don't know"),
                Err(e) => {
                    debug!(peer = %peer.fmt_short(), "control stream ended: {e:#}");
                    break;
                }
            }
        }
        self.detach(peer, conn_id);
    }

    fn detach(&self, peer: EndpointId, conn_id: usize) {
        let removed = {
            let mut peers = self.0.peers.lock().unwrap();
            // A duplicate that lost the tie-break must not remove the winner.
            match peers.get(&peer) {
                Some(p) if p.conn.stable_id() == conn_id => peers.remove(&peer),
                _ => None,
            }
        };
        if removed.is_none() {
            return;
        }
        info!(peer = %peer.fmt_short(), "disconnected");
        let (was_member, ended) = {
            let mut slot = self.0.call.lock().unwrap();
            match &mut *slot {
                CallSlot::InCall(g) if g.involves(&peer) => {
                    let was_member = g.remove(&peer);
                    (was_member, g.is_empty().then_some(g.id))
                }
                CallSlot::Ringing(r) if r.from == peer => {
                    *slot = CallSlot::Idle;
                    (false, None)
                }
                _ => (false, None),
            }
        };
        if was_member {
            self.notice(Notice::ConnectionLost { name: self.display_name(&peer) });
        }
        if let Some(call) = ended {
            self.end_call(call);
        }
        self.0.guests.lock().unwrap().remove(&peer);
        self.changed();
    }

    fn on_message(&self, from: EndpointId, msg: Control) {
        match msg {
            Control::Hello { name, relation, call } => {
                let before = self
                    .0
                    .peers
                    .lock()
                    .unwrap()
                    .get_mut(&from)
                    .map(|peer| std::mem::replace(&mut peer.call, call))
                    .flatten();
                let name = clean_name(&name).unwrap_or_else(|_| from.fmt_short().to_string());
                self.reconcile(from, name, relation, call);
                if self.0.peers.lock().unwrap().contains_key(&from) {
                    self.on_whereabouts(from, before, call);
                }
                self.changed();
            }
            Control::Chat { id, text } => self.on_chat(from, 0, id, 0, text, None),
            Control::ChatFile { id, text, file } => self.on_chat(from, 0, id, 0, text, Some(file)),
            Control::Dm { seq, id, at_ms, text, file } => self.on_chat(from, seq.max(1), id, at_ms, text, file),
            Control::DmSync { upto } => self.on_dm_progress(from, upto, true),
            Control::DmAck { upto } => self.on_dm_progress(from, upto, false),
            Control::Rooms { ops } => self.on_room_ops(from, ops),
            Control::RoomSync { room, have } => self.on_room_sync(from, room, have),
            Control::RoomMessages { messages } => self.on_room_messages(from, messages),
            Control::Activity { game } => self.on_activity(from, game),
            msg @ (Control::Screen { .. } | Control::Watch { .. } | Control::Keyframe { .. }) => {
                self.on_screen_message(from, msg)
            }
            other => self.on_call_message(from, other),
        }
    }

    fn send(&self, to: &EndpointId, msg: Control) {
        if let Some(peer) = self.0.peers.lock().unwrap().get(to) {
            let _ = peer.tx.send(msg);
        }
    }

    fn send_hello(&self, to: EndpointId) {
        let (name, relation) = {
            let stored = self.0.stored.lock().unwrap();
            let relation = stored.contacts.get(&to).map_or(Relation::None, |c| c.state.relation());
            (stored.name.clone(), relation)
        };
        let call = self.0.call.lock().unwrap().call_id();
        self.send(&to, Control::Hello { name, relation, call });
    }

    fn broadcast_hello(&self) {
        let ids: Vec<_> = self.0.peers.lock().unwrap().keys().copied().collect();
        for id in ids {
            self.send_hello(id);
        }
    }

    fn drop_peer(&self, id: &EndpointId, code: u32) {
        // Let the last hello go out before closing.
        let Some(peer) = self.0.peers.lock().unwrap().remove(id) else { return };
        self.0.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            peer.conn.close(code.into(), b"");
        });
        self.changed();
    }

    // ----- helpers -----

    fn update_stored(&self, f: impl FnOnce(&mut Stored)) {
        let snapshot = {
            let mut stored = self.0.stored.lock().unwrap();
            f(&mut stored);
            stored.clone()
        };
        if let Err(e) = self.0.store.save(&snapshot) {
            warn!("saving state failed: {e:#}");
        }
        self.changed();
    }

    fn display_name(&self, id: &EndpointId) -> String {
        {
            let stored = self.0.stored.lock().unwrap();
            if let Some(c) = stored.contacts.get(id) {
                return c.name.clone();
            }
            if let Some(name) = stored.names.get(id) {
                return name.clone();
            }
            if let Some(name) = stored.rooms.states().find_map(|r| r.names.get(id).cloned()) {
                return name;
            }
        }
        self.0.guests.lock().unwrap().get(id).cloned().unwrap_or_else(|| id.fmt_short().to_string())
    }

    fn changed(&self) {
        (self.0.on_event)(Event::StateChanged);
    }

    fn notice(&self, notice: Notice) {
        (self.0.on_event)(Event::Notice(notice));
    }
}

async fn write_loop(mut send: SendStream, mut rx: mpsc::UnboundedReceiver<Control>) {
    while let Some(msg) = rx.recv().await {
        if let Err(e) = control::write(&mut send, &msg).await {
            debug!("control write failed: {e:#}");
            break;
        }
    }
}

/// What friends see of `game`, given our settings.
fn shown_playing(settings: &Settings, game: Option<&str>) -> Option<String> {
    let game = game.filter(|_| settings.show_playing)?;
    let hidden = settings.hidden_games.iter().any(|h| h.eq_ignore_ascii_case(game));
    (!hidden).then(|| game.to_string())
}

fn clean_name(name: &str) -> Result<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME_LEN).collect();
    if name.is_empty() {
        bail!("name can't be empty");
    }
    Ok(name)
}

fn default_name() -> String {
    std::env::var("USERNAME").ok().and_then(|n| clean_name(&n).ok()).unwrap_or_else(|| "nevar".into())
}

fn dm(m: Message) -> Control {
    Control::Dm { seq: m.seq, id: m.id, at_ms: m.at_ms, text: m.text, file: m.file }
}

fn new_call_id() -> CallId {
    RandomState::new().hash_one(SystemTime::now())
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
