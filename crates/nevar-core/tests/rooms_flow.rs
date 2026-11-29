//! Three services on one machine go through rooms: invitations, voice without ringing,
//! moderators and removal. Needs internet access: peers find each other through the relays.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use nevar_core::{
    EndpointId,
    rooms::{Role, RoomId},
    service::{AppState, Event, Notice, RoomView, Service},
    store::ContactState,
};

struct Peer {
    service: Service,
    notices: Arc<Mutex<Vec<Notice>>>,
    dir: PathBuf,
}

impl Peer {
    async fn start(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nevar-rooms-{name}-{}", rand_suffix()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let sink = notices.clone();
        let service = Service::start_without_audio(&dir, move |e| {
            if let Event::Notice(notice) = e {
                sink.lock().unwrap().push(notice);
            }
        })
        .await
        .unwrap();
        service.set_name(name).unwrap();
        let peer = Self { service, notices, dir };
        peer.wait_for("online", |s| s.me.online).await;
        peer
    }

    /// Quits and starts again from the same folder, the way closing and reopening nevar does.
    async fn restart(&mut self) {
        self.service.shutdown().await;
        let sink = self.notices.clone();
        self.service = Service::start_without_audio(&self.dir, move |e| {
            if let Event::Notice(notice) = e {
                sink.lock().unwrap().push(notice);
            }
        })
        .await
        .unwrap();
        self.wait_for("online again", |s| s.me.online).await;
    }

    fn texts(&self, room: RoomId) -> Vec<String> {
        self.service
            .room_messages(room)
            .into_iter()
            .filter(|l| l.kind == "message")
            .map(|l| format!("{}: {}", l.author, l.text))
            .collect()
    }

    async fn wait_texts(&self, room: RoomId, want: &[&str]) {
        for _ in 0..600 {
            if self.texts(room) == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("chat never became {want:?}; it's {:?}", self.texts(room));
    }

    fn id(&self) -> EndpointId {
        self.service.state().me.id.parse().unwrap()
    }

    async fn wait_for(&self, what: &str, check: impl Fn(&AppState) -> bool) {
        for _ in 0..600 {
            if check(&self.service.state()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for: {what}\nstate: {:#?}", self.service.state());
    }

    async fn wait_notice(&self, what: &str, check: impl Fn(&Notice) -> bool) {
        for _ in 0..200 {
            if self.notices.lock().unwrap().iter().any(&check) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never got {what}; got {:?}", self.notices.lock().unwrap());
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Unique per peer, even for two tests starting the same name at the same instant.
fn rand_suffix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("{}-{nanos}-{n}", std::process::id())
}

async fn befriend(a: &Peer, b: &Peer) {
    let (a_id, b_id) = (a.id(), b.id());
    a.service.add_friend(&b_id.to_string()).unwrap();
    b.wait_for("request arrives", |s| s.contacts.iter().any(|c| c.id == a_id.to_string())).await;
    b.service.accept_request(&a_id).unwrap();
    for (me, them) in [(a, b_id), (b, a_id)] {
        me.wait_for("friend online", |s| {
            s.contacts.iter().any(|c| c.id == them.to_string() && c.state == ContactState::Friend && c.online)
        })
        .await;
    }
}

fn room(state: &AppState, id: RoomId) -> Option<&RoomView> {
    state.rooms.iter().find(|r| r.id == id.to_string())
}

/// Names of everyone in the room's voice, us included, sorted.
fn here(state: &AppState, id: RoomId) -> Vec<String> {
    let mut names: Vec<_> =
        room(state, id).iter().flat_map(|r| r.members.iter().filter(|m| m.here).map(|m| m.name.clone())).collect();
    names.sort();
    names
}

/// Names of the people we're talking with, sorted.
fn talking(state: &AppState) -> Vec<String> {
    let mut names: Vec<_> = state.call.iter().flat_map(|c| c.members.iter().map(|m| m.name.clone())).collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn rooms_from_invitation_to_removal() {
    let (a, b, c) = tokio::join!(Peer::start("Ayse"), Peer::start("Burak"), Peer::start("Cem"));
    // Ayse knows both; Burak and Cem only know each other through the room.
    befriend(&a, &b).await;
    befriend(&a, &c).await;
    let (b_id, c_id) = (b.id(), c.id());

    let id = a.service.create_room("Oyun", &[b_id, c_id]).unwrap();
    assert_eq!(room(&a.service.state(), id).unwrap().role, Some(Role::Owner));
    for p in [&b, &c] {
        p.wait_for("invitation", |s| room(s, id).is_some_and(|r| r.role.is_none() && r.invited_by.is_some())).await;
        p.wait_notice("invite notice", |n| matches!(n, Notice::RoomInvite { name, by, .. } if name == "Oyun" && by == "Ayse"))
            .await;
    }
    // Not in yet: can't go into its voice.
    assert!(b.service.join_room(id).is_err());
    b.service.answer_room_invite(id, true).unwrap();
    c.service.answer_room_invite(id, true).unwrap();
    // Burak and Cem connect to each other because of the room and learn each other's names.
    for (p, other) in [(&b, "Cem"), (&c, "Burak")] {
        p.wait_for("roommate online", |s| {
            room(s, id).is_some_and(|r| r.members.len() == 3 && r.members.iter().any(|m| m.name == other && m.online))
        })
        .await;
    }

    // Alone in the room: in, but nobody to talk to.
    a.service.join_room(id).unwrap();
    let call = a.service.state().call.unwrap();
    assert_eq!(call.room_name.as_deref(), Some("Oyun"));
    assert!(call.can_moderate);
    b.wait_for("Ayse shows as in the room", |s| here(s, id) == ["Ayse"]).await;

    // Walking in, no ringing.
    b.service.join_room(id).unwrap();
    c.service.join_room(id).unwrap();
    for (p, others) in [(&a, ["Burak", "Cem"]), (&b, ["Ayse", "Cem"]), (&c, ["Ayse", "Burak"])] {
        p.wait_for("everyone talking", |s| talking(s) == others).await;
    }
    assert!(!c.service.state().call.unwrap().can_moderate);

    // Ayse makes Burak a moderator; he takes Cem out of the room altogether.
    a.service.set_moderator(id, &b_id, true).unwrap();
    b.wait_for("moderator", |s| room(s, id).is_some_and(|r| r.role == Some(Role::Moderator))).await;
    assert!(b.service.remove_from_room(id, &a.id()).is_err(), "never the owner");
    b.service.remove_from_room(id, &c_id).unwrap();
    c.wait_notice("removed", |n| matches!(n, Notice::RoomRemoved { name } if name == "Oyun")).await;
    c.wait_for("out of the room and its voice", |s| room(s, id).is_none() && s.call.is_none()).await;
    a.wait_for("Cem gone", |s| talking(s) == ["Burak"]).await;
    assert!(c.service.join_room(id).is_err());

    // The room outlives its owner leaving its voice.
    a.service.hang_up();
    b.wait_for("Burak alone in the room", |s| talking(s).is_empty() && s.call.is_some()).await;
    a.wait_for("Burak shows as in the room", |s| here(s, id) == ["Burak"]).await;

    // Deleting it takes it away from everyone.
    a.service.delete_room(id).unwrap();
    b.wait_notice("deleted", |n| matches!(n, Notice::RoomDeleted { name } if name == "Oyun")).await;
    b.wait_for("room gone", |s| room(s, id).is_none() && s.call.is_none()).await;
    assert!(a.service.state().rooms.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn declined_invitation_and_notifications() {
    let (a, b) = tokio::join!(Peer::start("Ayse"), Peer::start("Burak"));
    befriend(&a, &b).await;
    let b_id = b.id();

    let first = a.service.create_room("Film", &[b_id]).unwrap();
    b.wait_for("invited", |s| room(s, first).is_some()).await;
    b.service.answer_room_invite(first, false).unwrap();
    a.wait_for("nobody invited anymore", |s| room(s, first).is_some_and(|r| r.invited.is_empty())).await;
    assert!(room(&b.service.state(), first).is_none());
    // Invited again later, this time yes.
    a.service.invite_to_room(first, &b_id).unwrap();
    b.wait_for("invited again", |s| room(s, first).is_some()).await;
    b.service.answer_room_invite(first, true).unwrap();
    a.wait_for("Burak in", |s| room(s, first).is_some_and(|r| r.members.len() == 2)).await;

    // Burak asks to hear when someone goes in.
    b.service.set_room_notify(first, true);
    a.service.join_room(first).unwrap();
    b.wait_notice("someone went in", |n| matches!(n, Notice::RoomEntered { name, who, .. } if name == "Film" && who == "Ayse"))
        .await;

    // Renaming reaches members too.
    a.service.rename_room(first, "Sinema").unwrap();
    b.wait_for("renamed", |s| room(s, first).is_some_and(|r| r.name == "Sinema")).await;

    // Leaving for good.
    b.service.leave_room(first).unwrap();
    a.wait_for("Burak left", |s| room(s, first).is_some_and(|r| r.members.len() == 1)).await;
    assert!(!b.notices.lock().unwrap().iter().any(|n| matches!(n, Notice::RoomRemoved { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn room_chat_reaches_people_who_were_away() {
    let (a, b, mut c) = tokio::join!(Peer::start("Ayse"), Peer::start("Burak"), Peer::start("Cem"));
    befriend(&a, &b).await;
    befriend(&a, &c).await;
    let id = a.service.create_room("Oyun", &[b.id(), c.id()]).unwrap();
    for p in [&b, &c] {
        p.wait_for("invited", |s| room(s, id).is_some()).await;
        p.service.answer_room_invite(id, true).unwrap();
    }
    a.wait_for("both in", |s| room(s, id).is_some_and(|r| r.members.len() == 3)).await;
    // Comings show up in the chat of whoever saw them happen.
    for _ in 0..100 {
        if a.service.room_messages(id).iter().filter(|l| l.kind == "joined").count() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(a.service.room_messages(id).iter().filter(|l| l.kind == "joined").count(), 2);

    a.service.send_room_message(id, "selam").unwrap();
    b.wait_texts(id, &["Ayse: selam"]).await;
    c.wait_texts(id, &["Ayse: selam"]).await;
    b.wait_notice("message notice", |n| matches!(n, Notice::RoomMessage { who, text, .. } if who == "Ayse" && text == "selam"))
        .await;
    assert_eq!(room(&b.service.state(), id).unwrap().unread, 1);
    b.service.mark_room_read(id);
    assert_eq!(room(&b.service.state(), id).unwrap().unread, 0);

    // Cem closes nevar; Burak writes; Cem gets it when he's back, from whoever has it.
    c.service.shutdown().await;
    b.service.send_room_message(id, "Cem yokken").unwrap();
    a.wait_texts(id, &["Sen: selam", "Burak: Cem yokken"]).await;
    c.restart().await;
    c.wait_texts(id, &["Ayse: selam", "Burak: Cem yokken"]).await;
    // And what he writes after coming back still counts on from where he was.
    c.service.send_room_message(id, "geldim").unwrap();
    a.wait_texts(id, &["Sen: selam", "Burak: Cem yokken", "Cem: geldim"]).await;

    // Someone who isn't in the room can't write in it.
    let outsider = Peer::start("Dilek").await;
    assert!(outsider.service.send_room_message(id, "ben de").is_err());
}

/// Waits until `p` has the file and returns its bytes.
async fn file_arrives(p: &Peer, hash: &str) -> Vec<u8> {
    let hash = nevar_core::files::parse_hex(hash).unwrap();
    for _ in 0..600 {
        if let Some(path) = p.service.file_path(&hash) {
            return std::fs::read(path).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the file never came");
}

#[tokio::test(flavor = "multi_thread")]
async fn files_reach_people_from_whoever_has_them() {
    use nevar_core::service::FileSource;
    let (mut a, b, mut c) = tokio::join!(Peer::start("Ayse"), Peer::start("Burak"), Peer::start("Cem"));
    befriend(&a, &b).await;
    befriend(&a, &c).await;
    let id = a.service.create_room("Oyun", &[b.id(), c.id()]).unwrap();
    for p in [&b, &c] {
        p.wait_for("invited", |s| room(s, id).is_some()).await;
        p.service.answer_room_invite(id, true).unwrap();
    }
    a.wait_for("both in", |s| room(s, id).is_some_and(|r| r.members.len() == 3)).await;

    // Cem is away when Ayse shares a sound; Burak gets it by himself (sounds come on their own).
    c.service.shutdown().await;
    let song: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    a.service
        .send_room_file(id, FileSource::Bytes { name: "şarkı.mp3".into(), bytes: song.clone() }, "dinleyin")
        .await
        .unwrap();
    let line = a.service.room_messages(id).into_iter().find(|l| l.file.is_some()).unwrap();
    let hash = line.file.unwrap().hash;
    assert_eq!(file_arrives(&b, &hash).await, song);

    // Ayse goes away too; Cem comes back and gets both the message and the file from Burak.
    a.service.shutdown().await;
    c.restart().await;
    c.wait_texts(id, &["Ayse: dinleyin"]).await;
    assert_eq!(file_arrives(&c, &hash).await, song);

    // Other files wait for a click.
    a.restart().await;
    let doc = vec![42u8; 50_000];
    a.service.send_room_file(id, FileSource::Bytes { name: "notlar.pdf".into(), bytes: doc.clone() }, "").await.map_err(|e| format!("{e:#}")).unwrap();
    let wait_line = || async {
        for _ in 0..600 {
            if let Some(f) = b.service.room_messages(id).into_iter().filter_map(|l| l.file).find(|f| f.name == "notlar.pdf") {
                return f;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the pdf never showed up");
    };
    let pdf = wait_line().await;
    assert_eq!(pdf.state, "missing");
    b.service.download_file(&nevar_core::files::parse_hex(&pdf.hash).unwrap()).unwrap();
    assert_eq!(file_arrives(&b, &pdf.hash).await, doc);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_between_friends() {
    use nevar_core::service::FileSource;
    let (a, b) = tokio::join!(Peer::start("Ayse"), Peer::start("Burak"));
    befriend(&a, &b).await;
    let picture = vec![7u8; 120_000];
    a.service
        .send_file(&b.id(), FileSource::Bytes { name: "ekran.png".into(), bytes: picture.clone() }, "bak")
        .await
        .unwrap();
    let a_id = a.id();
    let mut hash = None;
    for _ in 0..300 {
        hash = b.service.messages(&a_id).into_iter().find_map(|m| m.file.map(|f| f.hash));
        if hash.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(file_arrives(&b, &hash.expect("the message came")).await, picture);
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_to_friends_wait_for_them() {
    use nevar_core::service::FileSource;
    let (a, mut b) = tokio::join!(Peer::start("Ayse"), Peer::start("Burak"));
    befriend(&a, &b).await;
    let (a_id, b_id) = (a.id(), b.id());

    // Burak closes nevar; Ayse writes and sends a picture anyway. They wait.
    b.service.shutdown().await;
    a.wait_for("Burak offline", |s| s.contacts.iter().any(|c| c.id == b_id.to_string() && !c.online)).await;
    a.service.send_message(&b_id, "neredesin").unwrap();
    let picture = vec![9u8; 80_000];
    a.service.send_file(&b_id, FileSource::Bytes { name: "foto.png".into(), bytes: picture.clone() }, "").await.unwrap();
    let mine = a.service.messages(&b_id);
    assert_eq!(mine.len(), 2);
    assert!(mine.iter().all(|m| m.waiting));

    // He's back: both arrive, in order, and stop waiting on Ayse's side.
    b.restart().await;
    for _ in 0..300 {
        if b.service.messages(&a_id).len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let got = b.service.messages(&a_id);
    assert_eq!(got.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["neredesin", ""]);
    assert_eq!(file_arrives(&b, &got[1].file.as_ref().unwrap().hash).await, picture);
    a.wait_for("delivered", |_| a.service.messages(&b_id).iter().all(|m| !m.waiting)).await;
    b.wait_notice("one notice for the pile", |n| matches!(n, Notice::Message { text, .. } if text == "neredesin")).await;

    // Both ways, and nothing doubles when they reconnect again.
    b.service.send_message(&a_id, "buradayım").unwrap();
    for _ in 0..300 {
        if a.service.messages(&b_id).len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    b.restart().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(a.service.messages(&b_id).len(), 3);
    assert_eq!(b.service.messages(&a_id).len(), 3);
}
