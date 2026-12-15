//! Reliable control messages between two peers, on one QUIC stream per connection.
//! Each message is a little-endian `u32` length followed by a postcard body.

use anyhow::{Result, bail};
use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use serde::{Deserialize, Serialize};

use crate::{
    files::Attachment,
    room_chat::RoomMessage,
    rooms::{Op, RoomId},
};

/// Upper bound for one message; anything larger is a broken or hostile peer.
const MAX_MESSAGE: usize = 1024 * 1024;

/// How I see the other person. Sent on connect and whenever it changes,
/// so both sides can reconcile (see `Service::reconcile`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Relation {
    #[default]
    None,
    /// I sent them a friend request.
    Requesting,
    Friend,
    /// I turned down their request; don't ask again.
    Declined,
}

/// Names one call, so messages about an old or another call are told apart. Random.
pub type CallId = u64;

/// Someone in a call, with the name the sender knows them by (the receiver may not know them).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub id: EndpointId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Control {
    /// First message each way, and again whenever my name, relation or call changes.
    /// `call` is the call I'm in or joining, so a member who isn't my friend keeps the
    /// connection open for it instead of turning me away.
    Hello { name: String, relation: Relation, call: Option<CallId> },
    /// Ring the other side into my call. `members` are the others already talking in it.
    Invite { call: CallId, members: Vec<Member> },
    Accept { call: CallId },
    /// Turned down a ring, or busy in another call.
    Decline { call: CallId },
    /// I just joined `call` (someone else rang me in): talk with me too.
    Join { call: CallId },
    /// Everyone I'm talking with in `call`, so a newcomer can reach them all.
    Members { call: CallId, members: Vec<EndpointId> },
    /// I left `call`, or stopped ringing you into it.
    Leave { call: CallId },
    /// A text message. `id` is random, so a message delivered twice is recognized.
    Chat { id: u64, text: String },
    // New in 0.5. Keep new variants at the end: postcard numbers them in order.
    /// Who runs `call`: the one who may take people out of it or silence them.
    /// Sent to newcomers along with `Members`.
    Host { call: CallId, host: EndpointId },
    /// From the host: `who` is out of `call`. Goes to everyone in it, `who` included.
    Remove { call: CallId, who: EndpointId },
    /// From the host: turn your mic off (`on`), or back on if it was the host who turned it
    /// off and you haven't touched it since (`!on`). You can always turn it back on yourself.
    /// From a silenced member to the host, `!on`: I turned my mic back on myself.
    Silence { call: CallId, on: bool },
    // New in 0.6.
    /// Changes to rooms we share. Sent in full on connecting, then as they happen.
    Rooms { ops: Vec<Op> },
    /// What I have of `room`'s chat, per author: send me what comes after.
    RoomSync { room: RoomId, have: Vec<(EndpointId, u64)> },
    /// Messages in rooms we share: new ones, or ones you asked for.
    RoomMessages { messages: Vec<RoomMessage> },
    /// A text message with a file. The file itself comes on its own stream when asked for.
    ChatFile { id: u64, text: String, file: Attachment },
    /// A message to a friend, numbered (`seq`) so nothing is lost or doubled. Replaces `Chat`
    /// and `ChatFile`, which only went out while both were online. `at_ms` is when it was written.
    Dm { seq: u64, id: u64, at_ms: u64, text: String, file: Option<Attachment> },
    /// On connecting: I have your messages up to `upto`; send me the rest.
    DmSync { upto: u64 },
    /// I have your messages up to `upto` (after each one arrives).
    DmAck { upto: u64 },
    // New in 0.7.
    /// The game I'm playing, or `None` when I stop (or stop showing it). Sent on connecting
    /// while playing, then as it changes.
    Activity { game: Option<String> },
    /// I started sharing my screen in `call` (or stopped: `None`). Sent to newcomers too.
    Screen { call: CallId, sharing: Option<ScreenInfo> },
    /// I want to watch your screen (`on`), or stop watching.
    Watch { call: CallId, on: bool },
    /// Your picture broke up here: send one that decodes on its own.
    Keyframe { call: CallId },
}

/// A shared screen, as others see it before watching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenInfo {
    /// The window's title, or "Ekran 1".
    pub title: String,
    /// Its sound comes along.
    pub audio: bool,
}

/// Room messages per [`Control::RoomMessages`]: at the longest, still well under [`MAX_MESSAGE`].
pub const ROOM_MESSAGES_PER_MESSAGE: usize = 16;

/// Changes per [`Control::Rooms`] message, to stay well under [`MAX_MESSAGE`].
pub const ROOM_OPS_PER_MESSAGE: usize = 100;

pub async fn write(send: &mut SendStream, msg: &Control) -> Result<()> {
    let body = postcard::to_stdvec(msg)?;
    send.write_all(&(body.len() as u32).to_le_bytes()).await?;
    send.write_all(&body).await?;
    Ok(())
}

/// Reads the next message. `None` for one we can't decode, probably because it comes
/// from a newer nevar: it's skipped, and the connection carries on.
pub async fn read(recv: &mut RecvStream) -> Result<Option<Control>> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        bail!("control message too large ({len} bytes)");
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body).ok())
}
