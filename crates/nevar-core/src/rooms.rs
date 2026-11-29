//! Rooms: voice rooms that are always there, joined without ringing anyone.
//!
//! There's no server, so every member keeps the room's history: a log of signed
//! changes (created, invited, accepted, removed, ...). Members swap logs whenever
//! they connect, and everyone replays the same log in the same order, so everyone
//! ends up with the same members and roles. A change only counts if its author was
//! allowed to make it at that point in the log; the signature proves who the author is.
//!
//! The order is a Lamport clock: each change gets a clock one higher than anything its
//! author had seen, and ties go to the smaller author ID. Two moderators removing
//! each other at the same moment therefore resolve the same way on every PC.

use std::collections::{BTreeMap, BTreeSet};

use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::EndpointId;

/// Names one room. Random, picked by whoever creates it.
pub type RoomId = u64;

/// Longest room name, in characters.
pub const MAX_ROOM_NAME: usize = 32;
/// Longest welcome text, in characters.
pub const MAX_WELCOME: usize = 600;
/// A room's log stops growing here; nobody needs more changes than this.
const MAX_CHANGES: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Create { name: String },
    /// From the owner or a moderator: `who` may join. `name` is what the inviter calls them.
    Invite { who: EndpointId, name: String },
    /// From someone invited: I'm in.
    Accept,
    /// From someone invited: no thanks. From a member: I'm leaving the room.
    Leave,
    /// From the owner or a moderator: `who` is out. Never the owner.
    Remove { who: EndpointId },
    /// From the owner: `who` becomes a moderator, or stops being one.
    Moderator { who: EndpointId, on: bool },
    /// From the owner.
    Rename { name: String },
    /// From the owner: the room is gone, for everyone.
    Delete,
    /// A welcome text for the top of the chat. No longer offered in the app, but kept
    /// so room logs from builds that had it still load.
    Welcome { text: String },
}

/// One signed change to one room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Op {
    pub room: RoomId,
    pub clock: u64,
    pub author: EndpointId,
    pub change: Change,
    pub signature: Signature,
}

impl Op {
    pub fn new(key: &SecretKey, room: RoomId, clock: u64, change: Change) -> Self {
        let author = key.public();
        let signature = key.sign(&signed_bytes(room, clock, &author, &change));
        Self { room, clock, author, change, signature }
    }

    pub fn is_authentic(&self) -> bool {
        self.author.verify(&signed_bytes(self.room, self.clock, &self.author, &self.change), &self.signature).is_ok()
    }

    fn key(&self) -> (u64, EndpointId) {
        (self.clock, self.author)
    }
}

fn signed_bytes(room: RoomId, clock: u64, author: &EndpointId, change: &Change) -> Vec<u8> {
    postcard::to_stdvec(&("nevar-room", room, clock, author, change)).expect("serializing a change")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Owner,
    Moderator,
    Member,
}

/// What a room's log adds up to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomState {
    pub id: RoomId,
    pub name: String,
    pub owner: EndpointId,
    /// Shown at the top of the room's chat; empty for none.
    pub welcome: String,
    pub members: BTreeMap<EndpointId, Role>,
    /// Invited and not answered yet, with who invited them.
    pub invited: BTreeMap<EndpointId, EndpointId>,
    /// The names inviters gave people, for members we don't otherwise know.
    pub names: BTreeMap<EndpointId, String>,
    pub deleted: bool,
    /// Everyone the log mentions, past or present: they're the ones to send it to.
    pub everyone: BTreeSet<EndpointId>,
}

impl RoomState {
    pub fn role(&self, id: &EndpointId) -> Option<Role> {
        if self.deleted { None } else { self.members.get(id).copied() }
    }

    pub fn is_member(&self, id: &EndpointId) -> bool {
        self.role(id).is_some()
    }

    /// Owner or moderator: may invite and remove people.
    pub fn manages(&self, id: &EndpointId) -> bool {
        matches!(self.role(id), Some(Role::Owner | Role::Moderator))
    }

    pub fn is_invited(&self, id: &EndpointId) -> bool {
        !self.deleted && self.invited.contains_key(id)
    }

    /// Whether `author` may make `change` right now.
    pub fn allows(&self, author: &EndpointId, change: &Change) -> bool {
        if self.deleted {
            return false;
        }
        match change {
            Change::Create { .. } => false,
            Change::Invite { who, .. } => {
                self.manages(author) && !self.members.contains_key(who) && !self.invited.contains_key(who)
            }
            Change::Accept => self.invited.contains_key(author),
            Change::Leave => {
                self.invited.contains_key(author) || matches!(self.role(author), Some(Role::Moderator | Role::Member))
            }
            Change::Remove { who } => {
                self.manages(author)
                    && who != &self.owner
                    && (self.members.contains_key(who) || self.invited.contains_key(who))
            }
            Change::Moderator { who, on } => {
                *author == self.owner
                    && match self.role(who) {
                        Some(Role::Member) => *on,
                        Some(Role::Moderator) => !*on,
                        _ => false,
                    }
            }
            Change::Rename { name } => *author == self.owner && clean_room_name(name).is_some(),
            Change::Delete => *author == self.owner,
            Change::Welcome { text } => self.manages(author) && text.chars().count() <= MAX_WELCOME,
        }
    }

    fn apply(&mut self, author: EndpointId, change: &Change) {
        match change {
            Change::Create { .. } => {}
            Change::Invite { who, name } => {
                self.invited.insert(*who, author);
                if let Some(name) = clean_room_name(name) {
                    self.names.insert(*who, name);
                }
                self.everyone.insert(*who);
            }
            Change::Accept => {
                self.invited.remove(&author);
                self.members.insert(author, Role::Member);
            }
            Change::Leave => {
                self.invited.remove(&author);
                self.members.remove(&author);
            }
            Change::Remove { who } => {
                self.invited.remove(who);
                self.members.remove(who);
            }
            Change::Moderator { who, on } => {
                self.members.insert(*who, if *on { Role::Moderator } else { Role::Member });
            }
            Change::Rename { name } => self.name = clean_room_name(name).unwrap_or_default(),
            Change::Delete => self.deleted = true,
            Change::Welcome { text } => self.welcome = clean_welcome(text),
        }
    }
}

/// One room's changes, kept in replay order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoomLog {
    ops: Vec<Op>,
}

impl RoomLog {
    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    /// The clock for the next change we make: past everything we've seen.
    pub fn next_clock(&self) -> u64 {
        self.ops.last().map_or(0, |o| o.clock + 1)
    }

    /// Adds a change we don't have yet. Returns whether it was new.
    /// Forged and duplicate changes are dropped; ones that aren't allowed are kept
    /// (a change that arrives later may come before them) but don't count when replayed.
    pub fn insert(&mut self, op: Op) -> bool {
        if self.ops.len() >= MAX_CHANGES || !op.is_authentic() {
            return false;
        }
        match self.ops.binary_search_by_key(&op.key(), Op::key) {
            Ok(_) => false,
            Err(at) => {
                self.ops.insert(at, op);
                true
            }
        }
    }

    /// Replays the log. `None` until we have the change that created the room.
    pub fn state(&self) -> Option<RoomState> {
        let mut ops = self.ops.iter();
        let (create, name) = ops.find_map(|o| match &o.change {
            Change::Create { name } => Some((o, name)),
            _ => None,
        })?;
        let mut state = RoomState {
            id: create.room,
            name: clean_room_name(name).unwrap_or_else(|| "oda".into()),
            owner: create.author,
            welcome: String::new(),
            members: BTreeMap::from([(create.author, Role::Owner)]),
            invited: BTreeMap::new(),
            names: BTreeMap::new(),
            deleted: false,
            everyone: BTreeSet::from([create.author]),
        };
        // Anything before the creation doesn't count: the room didn't exist yet.
        for op in ops {
            state.everyone.insert(op.author);
            if state.allows(&op.author, &op.change) {
                state.apply(op.author, &op.change);
            }
        }
        Some(state)
    }
}

/// Every room we've heard of, including ones we left or that were deleted:
/// we keep their logs so we can tell others what happened.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rooms {
    pub logs: BTreeMap<RoomId, RoomLog>,
    /// Rooms whose comings and goings we get Windows notifications for.
    pub notify: BTreeSet<RoomId>,
}

impl Rooms {
    pub fn state(&self, room: RoomId) -> Option<RoomState> {
        self.logs.get(&room)?.state()
    }

    /// Every room, replayed.
    pub fn states(&self) -> impl Iterator<Item = RoomState> + '_ {
        self.logs.values().filter_map(RoomLog::state)
    }

    /// Adds changes someone sent us. Rooms that don't mention `me` are ignored: they're
    /// none of our business. Returns the changes that were new to us, to pass on.
    pub fn merge(&mut self, me: &EndpointId, ops: Vec<Op>) -> Vec<Op> {
        let mut fresh = Vec::new();
        let mut new_rooms = BTreeSet::new();
        for op in ops {
            if !self.logs.contains_key(&op.room) {
                new_rooms.insert(op.room);
            }
            let log = self.logs.entry(op.room).or_default();
            if log.insert(op.clone()) {
                fresh.push(op);
            }
        }
        // Rooms we just heard of but have nothing to do with: forget them again.
        for room in new_rooms {
            if self.state(room).is_none_or(|s| !s.everyone.contains(me)) {
                self.logs.remove(&room);
            }
        }
        fresh.retain(|o| self.logs.contains_key(&o.room));
        fresh
    }

    /// Makes a change of our own, if it's allowed. Returns it, to send to the others.
    pub fn change(&mut self, key: &SecretKey, room: RoomId, change: Change) -> Option<Op> {
        let log = self.logs.entry(room).or_default();
        let allowed = match (&change, log.state()) {
            (Change::Create { .. }, None) => log.ops.is_empty(),
            (_, Some(state)) => state.allows(&key.public(), &change),
            _ => false,
        };
        if !allowed {
            if log.ops.is_empty() {
                self.logs.remove(&room);
            }
            return None;
        }
        let op = Op::new(key, room, log.next_clock(), change);
        log.insert(op.clone());
        Some(op)
    }
}

/// Trims a welcome text, keeping line breaks.
pub fn clean_welcome(text: &str) -> String {
    let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n').take(MAX_WELCOME).collect();
    text.trim().to_string()
}

/// Trims a room name; `None` if nothing is left.
pub fn clean_room_name(name: &str) -> Option<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_ROOM_NAME).collect();
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> SecretKey {
        SecretKey::from_bytes(&[n; 32])
    }

    /// Owner 1 creates room 7 and brings in 2 and 3, with 2 as a moderator.
    fn room() -> (Rooms, SecretKey, SecretKey, SecretKey) {
        let (a, b, c) = (key(1), key(2), key(3));
        let mut r = Rooms::default();
        r.change(&a, 7, Change::Create { name: "Oyun".into() }).unwrap();
        r.change(&a, 7, Change::Invite { who: b.public(), name: "Bora".into() }).unwrap();
        r.change(&b, 7, Change::Accept).unwrap();
        r.change(&a, 7, Change::Invite { who: c.public(), name: "Cem".into() }).unwrap();
        r.change(&c, 7, Change::Accept).unwrap();
        r.change(&a, 7, Change::Moderator { who: b.public(), on: true }).unwrap();
        (r, a, b, c)
    }

    #[test]
    fn invitations_need_an_answer() {
        let (a, b) = (key(1), key(2));
        let mut r = Rooms::default();
        r.change(&a, 7, Change::Create { name: " Oyun ".into() }).unwrap();
        r.change(&a, 7, Change::Invite { who: b.public(), name: "Bora".into() }).unwrap();
        let s = r.state(7).unwrap();
        assert_eq!(s.name, "Oyun");
        assert!(s.is_invited(&b.public()));
        assert!(!s.is_member(&b.public()), "invited isn't in yet");
        r.change(&b, 7, Change::Accept).unwrap();
        let s = r.state(7).unwrap();
        assert_eq!(s.role(&b.public()), Some(Role::Member));
        assert!(!s.is_invited(&b.public()));
    }

    #[test]
    fn roles_limit_who_does_what() {
        let (mut r, a, b, c) = room();
        let d = key(4);
        // A plain member can't invite or remove.
        assert!(r.change(&c, 7, Change::Invite { who: d.public(), name: "D".into() }).is_none());
        assert!(r.change(&c, 7, Change::Remove { who: b.public() }).is_none());
        // A moderator can, but never the owner, and can't hand out roles or rename.
        assert!(r.change(&b, 7, Change::Remove { who: a.public() }).is_none());
        assert!(r.change(&b, 7, Change::Moderator { who: c.public(), on: true }).is_none());
        assert!(r.change(&b, 7, Change::Rename { name: "x".into() }).is_none());
        assert!(r.change(&c, 7, Change::Welcome { text: "selam".into() }).is_none());
        assert!(r.change(&b, 7, Change::Welcome { text: " Hoş geldin!\nKüfür yok. ".into() }).is_some());
        assert_eq!(r.state(7).unwrap().welcome, "Hoş geldin!\nKüfür yok.");
        assert!(r.change(&b, 7, Change::Invite { who: d.public(), name: "D".into() }).is_some());
        assert!(r.change(&b, 7, Change::Remove { who: c.public() }).is_some());
        assert!(!r.state(7).unwrap().is_member(&c.public()));
        // The owner can't leave, only delete.
        assert!(r.change(&a, 7, Change::Leave).is_none());
        assert!(r.change(&a, 7, Change::Delete).is_some());
        let s = r.state(7).unwrap();
        assert!(s.deleted && !s.is_member(&b.public()));
        assert!(r.change(&b, 7, Change::Leave).is_none(), "nothing happens in a deleted room");
    }

    #[test]
    fn everyone_ends_up_the_same_whatever_the_order() {
        let (base, a, b, c) = room();
        let me = a.public();
        // 3 becomes a moderator too; then 2 and 3 remove each other at the same moment.
        let mut owner = base.clone();
        let promote = owner.change(&a, 7, Change::Moderator { who: c.public(), on: true }).unwrap();
        let mut at_b = base.clone();
        at_b.merge(&b.public(), vec![promote.clone()]);
        let mut at_c = base.clone();
        at_c.merge(&c.public(), vec![promote.clone()]);
        let kick_c = at_b.change(&b, 7, Change::Remove { who: c.public() }).unwrap();
        let kick_b = at_c.change(&c, 7, Change::Remove { who: b.public() }).unwrap();
        assert_eq!(kick_b.clock, kick_c.clock);

        let mut one = owner.clone();
        one.merge(&me, vec![kick_b.clone(), kick_c.clone()]);
        let mut two = owner.clone();
        two.merge(&me, vec![kick_c, kick_b]);
        assert_eq!(one.state(7), two.state(7));
        // The smaller ID's change comes first, so 2 removes 3 and 3's change no longer counts.
        let s = one.state(7).unwrap();
        assert!(s.is_member(&b.public()));
        assert!(!s.is_member(&c.public()));
    }

    #[test]
    fn forged_changes_are_dropped() {
        let (mut r, a, b, _) = room();
        let mut forged = Op::new(&b, 7, 100, Change::Delete);
        forged.author = a.public();
        assert!(r.merge(&a.public(), vec![forged]).is_empty());
        assert!(!r.state(7).unwrap().deleted);
        // Allowed by signature but not by role: kept, but doesn't count.
        let sneaky = Op::new(&b, 7, 100, Change::Delete);
        assert_eq!(r.merge(&a.public(), vec![sneaky.clone()]).len(), 1);
        assert!(!r.state(7).unwrap().deleted);
        assert!(r.merge(&a.public(), vec![sneaky]).is_empty(), "already have it");
    }

    #[test]
    fn rooms_that_dont_involve_us_are_ignored() {
        let (r, a, _, _) = room();
        let stranger = key(9).public();
        let mut theirs = Rooms::default();
        assert!(theirs.merge(&stranger, r.logs[&7].ops().to_vec()).is_empty());
        assert!(theirs.logs.is_empty());
        // Someone who was invited keeps it.
        let mut invited = Rooms::default();
        let mut log = r.clone();
        log.change(&a, 7, Change::Invite { who: stranger, name: "S".into() }).unwrap();
        assert!(!invited.merge(&stranger, log.logs[&7].ops().to_vec()).is_empty());
        assert!(invited.state(7).unwrap().is_invited(&stranger));
    }

    #[test]
    fn survives_a_save() {
        let (r, ..) = room();
        let json = serde_json::to_string(&r).unwrap();
        let back: Rooms = serde_json::from_str(&json).unwrap();
        assert_eq!(back.state(7), r.state(7));
    }
}
