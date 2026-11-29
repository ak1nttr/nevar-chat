//! A room's text chat. There's no server, so every member keeps the chat and members
//! fill each other in when they connect: whatever was said while you were away comes
//! from whoever was there.
//!
//! Each author numbers their own messages in a room 1, 2, 3, ... and signs them, so
//! "what do you have?" is one number per author, and nobody can put words in someone
//! else's mouth. Lines like "Emre joined" are made locally from the room's changes and
//! never travel.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::{EndpointId, files::Attachment, rooms::RoomId};

/// Lines kept per room; older ones are forgotten.
const KEEP: usize = 1000;

/// One message someone wrote in a room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessage {
    pub room: RoomId,
    pub author: EndpointId,
    /// The author's own count of their messages in this room, from 1.
    pub seq: u64,
    /// Unix milliseconds by the author's clock.
    pub at_ms: u64,
    /// May be empty when there's a file.
    pub text: String,
    #[serde(default)]
    pub file: Option<Attachment>,
    pub signature: Signature,
}

impl RoomMessage {
    pub fn new(key: &SecretKey, room: RoomId, seq: u64, at_ms: u64, text: String, file: Option<Attachment>) -> Self {
        let author = key.public();
        let signature = key.sign(&signed_bytes(room, &author, seq, at_ms, &text, file.as_ref()));
        Self { room, author, seq, at_ms, text, file, signature }
    }

    pub fn is_authentic(&self) -> bool {
        let bytes = signed_bytes(self.room, &self.author, self.seq, self.at_ms, &self.text, self.file.as_ref());
        self.author.verify(&bytes, &self.signature).is_ok()
    }
}

fn signed_bytes(room: RoomId, author: &EndpointId, seq: u64, at_ms: u64, text: &str, file: Option<&Attachment>) -> Vec<u8> {
    // Messages without a file sign exactly what they did before files existed.
    match file {
        None => postcard::to_stdvec(&("nevar-room-message", room, author, seq, at_ms, text)),
        Some(file) => postcard::to_stdvec(&("nevar-room-message", room, author, seq, at_ms, text, file)),
    }
    .expect("serializing a message")
}

/// Something that happened to the room, shown between messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Happening {
    Joined { who: EndpointId },
    Left { who: EndpointId },
    Removed { who: EndpointId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Line {
    Message(RoomMessage),
    /// Made here, when we heard of it; `at_ms` is our clock.
    Happening { at_ms: u64, what: Happening },
}

impl Line {
    pub fn at_ms(&self) -> u64 {
        match self {
            Line::Message(m) => m.at_ms,
            Line::Happening { at_ms, .. } => *at_ms,
        }
    }
}

/// What we have from each author: everything up to `upto`, plus some later ones that
/// arrived early.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Have {
    upto: u64,
    ahead: BTreeSet<u64>,
}

impl Have {
    fn has(&self, seq: u64) -> bool {
        seq <= self.upto || self.ahead.contains(&seq)
    }

    fn add(&mut self, seq: u64) {
        self.ahead.insert(seq);
        while self.ahead.remove(&(self.upto + 1)) {
            self.upto += 1;
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomChat {
    /// Oldest first, by time.
    pub lines: VecDeque<Line>,
    /// Arrived since the chat was last open.
    pub unread: u32,
    have: BTreeMap<EndpointId, Have>,
}

impl RoomChat {
    /// Adds a message. Returns false for one we already have.
    fn insert(&mut self, message: RoomMessage) -> bool {
        let have = self.have.entry(message.author).or_default();
        if message.seq == 0 || have.has(message.seq) {
            return false;
        }
        have.add(message.seq);
        self.place(Line::Message(message));
        true
    }

    /// Puts a line in time order. Mostly it's the newest, so look from the end.
    fn place(&mut self, line: Line) {
        let at = line.at_ms();
        let pos = self.lines.iter().rposition(|l| l.at_ms() <= at).map_or(0, |i| i + 1);
        self.lines.insert(pos, line);
        while self.lines.len() > KEEP {
            self.lines.pop_front();
        }
    }

    /// For asking someone what we're missing.
    pub fn summary(&self) -> Vec<(EndpointId, u64)> {
        self.have.iter().map(|(author, h)| (*author, h.upto)).collect()
    }

    /// The messages someone with `theirs` (see [`RoomChat::summary`]) doesn't have yet.
    pub fn missing_for(&self, theirs: &[(EndpointId, u64)]) -> Vec<RoomMessage> {
        let theirs: BTreeMap<_, _> = theirs.iter().copied().collect();
        self.lines
            .iter()
            .filter_map(|l| match l {
                Line::Message(m) if m.seq > theirs.get(&m.author).copied().unwrap_or(0) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    fn next_seq(&self, me: &EndpointId) -> u64 {
        self.have.get(me).map_or(0, |h| h.upto.max(h.ahead.last().copied().unwrap_or(0))) + 1
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomChats {
    pub rooms: BTreeMap<RoomId, RoomChat>,
}

impl RoomChats {
    /// Writes a message of our own.
    pub fn write(&mut self, key: &SecretKey, room: RoomId, at_ms: u64, text: String, file: Option<Attachment>) -> RoomMessage {
        let chat = self.rooms.entry(room).or_default();
        let message = RoomMessage::new(key, room, chat.next_seq(&key.public()), at_ms, text, file);
        chat.insert(message.clone());
        message
    }

    /// Adds someone's message (already checked). Returns whether it was new.
    pub fn receive(&mut self, message: RoomMessage, me: &EndpointId) -> bool {
        let unread = message.author != *me;
        let chat = self.rooms.entry(message.room).or_default();
        let new = chat.insert(message);
        if new && unread {
            chat.unread += 1;
        }
        new
    }

    pub fn happened(&mut self, room: RoomId, at_ms: u64, what: Happening) {
        let chat = self.rooms.entry(room).or_default();
        // Two changes landing at once can both report the same coming or going.
        let repeat = chat.lines.iter().rev().take(10).any(|l| {
            matches!(l, Line::Happening { at_ms: t, what: w } if *w == what && t.abs_diff(at_ms) < 60_000)
        });
        if !repeat {
            chat.place(Line::Happening { at_ms, what });
        }
    }

    /// Returns whether anything changed.
    pub fn mark_read(&mut self, room: RoomId) -> bool {
        match self.rooms.get_mut(&room) {
            Some(chat) if chat.unread > 0 => {
                chat.unread = 0;
                true
            }
            _ => false,
        }
    }

    pub fn unread(&self, room: RoomId) -> u32 {
        self.rooms.get(&room).map_or(0, |c| c.unread)
    }
}

pub struct RoomChatStore {
    path: PathBuf,
}

impl RoomChatStore {
    pub fn new(dir: &Path) -> Self {
        Self { path: dir.join("room-messages.json") }
    }

    pub fn load(&self) -> Result<RoomChats> {
        if !self.path.exists() {
            return Ok(RoomChats::default());
        }
        let text = fs::read_to_string(&self.path).with_context(|| format!("reading {}", self.path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", self.path.display()))
    }

    /// Writes atomically, so a crash mid-save can't corrupt the file.
    pub fn save(&self, chats: &RoomChats) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(chats)?)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> SecretKey {
        SecretKey::from_bytes(&[n; 32])
    }

    #[test]
    fn fills_in_what_the_other_side_missed() {
        let (a, b) = (key(1), key(2));
        let mut at_a = RoomChats::default();
        let mut at_b = RoomChats::default();
        for (i, text) in ["selam", "kimse yok mu", "neyse"].into_iter().enumerate() {
            let m = at_a.write(&a, 7, 100 + i as u64, text.into(), None);
            if i == 0 {
                assert!(at_b.receive(m, &b.public()));
            }
        }
        // B only has the first: asking with its summary gets the other two.
        let missing = at_a.rooms[&7].missing_for(&at_b.rooms[&7].summary());
        assert_eq!(missing.iter().map(|m| m.seq).collect::<Vec<_>>(), [2, 3]);
        for m in missing.iter().rev() {
            assert!(at_b.receive(m.clone(), &b.public()), "out of order is fine");
        }
        assert!(!at_b.receive(missing[0].clone(), &b.public()), "twice isn't");
        assert_eq!(at_b.unread(7), 3);
        let texts: Vec<_> = at_b.rooms[&7]
            .lines
            .iter()
            .map(|l| match l {
                Line::Message(m) => m.text.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(texts, ["selam", "kimse yok mu", "neyse"]);
        assert!(at_a.rooms[&7].missing_for(&at_b.rooms[&7].summary()).is_empty());
        assert!(at_b.mark_read(7));
    }

    #[test]
    fn our_own_numbering_survives_a_restart() {
        let a = key(1);
        let mut chats = RoomChats::default();
        chats.write(&a, 7, 1, "bir".into(), None);
        let mut back: RoomChats = serde_json::from_str(&serde_json::to_string(&chats).unwrap()).unwrap();
        let second = back.write(&a, 7, 2, "iki".into(), None);
        assert_eq!(second.seq, 2);
        assert_eq!(back.unread(7), 0, "our own messages aren't unread");
    }

    #[test]
    fn forgery_shows() {
        let (a, b) = (key(1), key(2));
        let mut m = RoomMessage::new(&a, 7, 1, 5, "ben yazdım".into(), None);
        assert!(m.is_authentic());
        m.text = "ben yazmadım".into();
        assert!(!m.is_authentic());
        let mut other = RoomMessage::new(&b, 7, 1, 5, "x".into(), None);
        other.author = a.public();
        assert!(!other.is_authentic());
    }

    #[test]
    fn happenings_sit_in_time_order() {
        let a = key(1);
        let mut chats = RoomChats::default();
        chats.write(&a, 7, 10, "önce".into(), None);
        chats.write(&a, 7, 30, "sonra".into(), None);
        chats.happened(7, 20, Happening::Joined { who: key(2).public() });
        assert!(matches!(chats.rooms[&7].lines[1], Line::Happening { at_ms: 20, .. }));
    }
}
