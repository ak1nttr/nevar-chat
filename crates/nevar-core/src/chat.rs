//! Messages with friends. Each side keeps its own history in one JSON file.
//!
//! What you write is numbered 1, 2, 3, ... per friend and stays in your history as
//! "waiting" until they say they have it. Whenever the two of you connect, each says how
//! far they've got from the other, and whatever's missing goes out then. So messages to a
//! friend who's offline go out when they come online, as long as you're online too.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::EndpointId;

/// Longest message, in characters.
pub const MAX_MESSAGE_CHARS: usize = 2000;
/// Messages kept per friend; older ones are forgotten.
const KEEP: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub id: u64,
    /// Our count of our own messages to this friend, or theirs of theirs to us, from 1.
    /// 0 for messages from before nevar numbered them.
    #[serde(default)]
    pub seq: u64,
    pub from_me: bool,
    pub text: String,
    /// Unix milliseconds by the writer's clock, when it was written.
    pub at_ms: u64,
    #[serde(default)]
    pub file: Option<crate::files::Attachment>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Chat {
    /// Oldest first, by when they were written.
    pub messages: VecDeque<Message>,
    /// Arrived since the chat was last open.
    pub unread: u32,
    /// The number of our latest message.
    pub sent: u64,
    /// They have our messages up to this number.
    pub delivered: u64,
    /// We have theirs up to this number...
    pub received: u64,
    /// ... and these later ones that came early.
    pub ahead: BTreeSet<u64>,
}

impl Chat {
    /// Puts a message in time order. Mostly it's the newest, so look from the end.
    fn place(&mut self, message: Message) {
        let pos = self.messages.iter().rposition(|m| m.at_ms <= message.at_ms).map_or(0, |i| i + 1);
        self.messages.insert(pos, message);
        while self.messages.len() > KEEP {
            self.messages.pop_front();
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub chats: BTreeMap<EndpointId, Chat>,
}

impl History {
    /// Writes a message of ours, numbered, waiting until they have it.
    pub fn write(&mut self, with: EndpointId, id: u64, text: String, at_ms: u64, file: Option<crate::files::Attachment>) -> Message {
        let chat = self.chats.entry(with).or_default();
        chat.sent += 1;
        let message = Message { id, seq: chat.sent, from_me: true, text, at_ms, file };
        chat.place(message.clone());
        message
    }

    /// Adds one of their messages. Returns false for one we already have.
    pub fn receive(&mut self, with: EndpointId, message: Message) -> bool {
        if message.seq == 0 {
            return self.push(with, message);
        }
        let chat = self.chats.entry(with).or_default();
        if message.seq <= chat.received || !chat.ahead.insert(message.seq) {
            return false;
        }
        while chat.ahead.remove(&(chat.received + 1)) {
            chat.received += 1;
        }
        chat.unread += 1;
        chat.place(Message { from_me: false, ..message });
        true
    }

    /// How far we've got with their messages, to tell them.
    pub fn received(&self, with: &EndpointId) -> u64 {
        self.chats.get(with).map_or(0, |c| c.received)
    }

    /// They have ours up to `upto`. Returns whether that's news.
    pub fn delivered(&mut self, with: &EndpointId, upto: u64) -> bool {
        match self.chats.get_mut(with) {
            Some(chat) if upto > chat.delivered => {
                chat.delivered = upto.min(chat.sent);
                true
            }
            _ => false,
        }
    }

    /// Ours they don't have yet, oldest first.
    pub fn undelivered(&self, with: &EndpointId) -> Vec<Message> {
        let Some(chat) = self.chats.get(with) else { return Vec::new() };
        chat.messages.iter().filter(|m| m.from_me && m.seq > chat.delivered).cloned().collect()
    }

    /// Whether this one of ours hasn't reached them yet.
    pub fn is_waiting(&self, with: &EndpointId, message: &Message) -> bool {
        message.from_me && self.chats.get(with).is_some_and(|c| message.seq > c.delivered)
    }

    /// Adds a message from before numbering. Returns false for one we already have (the same ID twice).
    pub fn push(&mut self, with: EndpointId, message: Message) -> bool {
        let chat = self.chats.entry(with).or_default();
        if chat.messages.iter().rev().take(50).any(|m| m.id == message.id && m.from_me == message.from_me) {
            return false;
        }
        if !message.from_me {
            chat.unread += 1;
        }
        chat.messages.push_back(message);
        while chat.messages.len() > KEEP {
            chat.messages.pop_front();
        }
        true
    }

    pub fn unread(&self, with: &EndpointId) -> u32 {
        self.chats.get(with).map_or(0, |c| c.unread)
    }

    /// Returns whether anything changed.
    pub fn mark_read(&mut self, with: &EndpointId) -> bool {
        match self.chats.get_mut(with) {
            Some(chat) if chat.unread > 0 => {
                chat.unread = 0;
                true
            }
            _ => false,
        }
    }
}

/// Trims a message for sending; `None` if nothing is left.
pub fn clean_text(text: &str) -> Option<String> {
    // Keep line breaks and tabs, drop other control characters, then trim what's left.
    let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
    let text: String = text.trim().chars().take(MAX_MESSAGE_CHARS).collect();
    (!text.is_empty()).then_some(text)
}

pub struct HistoryStore {
    path: PathBuf,
}

impl HistoryStore {
    pub fn new(dir: &Path) -> Self {
        Self { path: dir.join("messages.json") }
    }

    pub fn load(&self) -> Result<History> {
        if !self.path.exists() {
            return Ok(History::default());
        }
        let text = fs::read_to_string(&self.path).with_context(|| format!("reading {}", self.path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", self.path.display()))
    }

    /// Writes atomically, so a crash mid-save can't corrupt the file.
    pub fn save(&self, history: &History) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(history)?)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn msg(id: u64, from_me: bool) -> Message {
        Message { id, seq: 0, from_me, text: format!("m{id}"), at_ms: id, file: None }
    }

    #[test]
    fn counts_unread_and_drops_duplicates() {
        let mut h = History::default();
        assert!(h.push(id(1), msg(1, false)));
        assert!(h.push(id(1), msg(2, true)));
        assert!(!h.push(id(1), msg(1, false)), "same message twice");
        assert_eq!(h.unread(&id(1)), 1);
        assert!(h.mark_read(&id(1)));
        assert!(!h.mark_read(&id(1)));
        assert_eq!(h.unread(&id(1)), 0);
    }

    fn theirs(seq: u64, at_ms: u64) -> Message {
        Message { id: 100 + seq, seq, from_me: false, text: format!("t{seq}"), at_ms, file: None }
    }

    #[test]
    fn ours_wait_until_they_say_they_have_them() {
        let mut h = History::default();
        let friend = id(1);
        let one = h.write(friend, 1, "bir".into(), 10, None);
        h.write(friend, 2, "iki".into(), 20, None);
        assert_eq!(one.seq, 1);
        assert_eq!(h.undelivered(&friend).len(), 2);
        assert!(h.is_waiting(&friend, &one));
        assert!(h.delivered(&friend, 1));
        assert!(!h.delivered(&friend, 1), "old news");
        assert_eq!(h.undelivered(&friend).iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["iki"]);
        assert!(!h.is_waiting(&friend, &one));
    }

    #[test]
    fn theirs_count_up_and_sit_in_time_order() {
        let mut h = History::default();
        let friend = id(1);
        h.write(friend, 1, "benimki".into(), 15, None);
        assert!(h.receive(friend, theirs(2, 20)));
        assert_eq!(h.received(&friend), 0, "still missing their first");
        assert!(h.receive(friend, theirs(1, 10)));
        assert_eq!(h.received(&friend), 2);
        assert!(!h.receive(friend, theirs(1, 10)), "twice");
        let order: Vec<_> = h.chats[&friend].messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(order, ["t1", "benimki", "t2"]);
        assert_eq!(h.unread(&friend), 2);
    }

    #[test]
    fn keeps_only_recent_messages() {
        let mut h = History::default();
        for i in 0..(KEEP as u64 + 20) {
            h.push(id(1), msg(i, true));
        }
        let chat = &h.chats[&id(1)];
        assert_eq!(chat.messages.len(), KEEP);
        assert_eq!(chat.messages.front().unwrap().id, 20);
    }

    #[test]
    fn cleans_text() {
        assert_eq!(clean_text("  \n "), None);
        assert_eq!(clean_text(" selam\nnasılsın \u{7} ").as_deref(), Some("selam\nnasılsın"));
        assert_eq!(clean_text(&"a".repeat(5000)).unwrap().chars().count(), MAX_MESSAGE_CHARS);
    }

    #[test]
    fn history_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("nevar-chat-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let store = HistoryStore::new(&dir);
        let mut h = History::default();
        h.push(id(3), msg(7, false));
        store.save(&h).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.chats[&id(3)].messages[0], msg(7, false));
        assert_eq!(loaded.unread(&id(3)), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
