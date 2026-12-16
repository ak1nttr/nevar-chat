//! Two services in a call: one shares a window (its own, off screen), the other watches.
//! Uses the graphics card and the public relays; ignored by default.
//! `cargo test -p nevar-core --test screen_flow -- --ignored --nocapture`

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use nevar_core::{
    EndpointId,
    screen::{
        sharer::Quality,
        sources::{Source, SourceKind, source_id},
        wire::VideoFrame,
    },
    service::{AppState, CallPhase, ScreenAudio, Service},
};
use windows::{
    Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    },
    core::w,
};

struct Peer {
    service: Service,
    dir: PathBuf,
}

impl Peer {
    async fn start(name: &str) -> Self {
        let suffix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("nevar-screen-{name}-{suffix}"));
        let service = Service::start_without_audio(&dir, |_| {}).await.unwrap();
        service.set_name(name).unwrap();
        Self { service, dir }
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
        panic!("timed out waiting for: {what}");
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::spawn(f).join().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens a window off screen, uses the graphics card and the relays"]
async fn share_and_watch_a_window() {
    let (a, b) = tokio::join!(Peer::start("Paylaşan"), Peer::start("İzleyen"));
    let (a_id, b_id) = (a.id(), b.id());
    let svc = a.service.clone();
    blocking(move || svc.add_friend(&b_id.to_string())).unwrap();
    b.wait_for("the request", |s| s.contacts.iter().any(|c| c.id == a_id.to_string())).await;
    let svc = b.service.clone();
    blocking(move || svc.accept_request(&a_id)).unwrap();
    a.wait_for("friends", |s| s.contacts.iter().any(|c| c.online)).await;

    let svc = a.service.clone();
    blocking(move || svc.call(&b_id)).unwrap();
    b.wait_for("ringing", |s| s.call.as_ref().is_some_and(|c| c.phase == CallPhase::Incoming)).await;
    let svc = b.service.clone();
    blocking(move || svc.accept_call()).unwrap();
    a.wait_for("in the call", |s| s.call.as_ref().is_some_and(|c| c.phase == CallPhase::Active)).await;

    // A window of our own, off screen, so nothing shows on the desktop. Windows close
    // with the thread that made them: this one lives until told to go.
    let (made, window) = std::sync::mpsc::channel();
    let (close, closing) = std::sync::mpsc::channel::<()>();
    let owner = std::thread::spawn(move || unsafe {
        let w = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("nevar paylaşım testi"),
            WS_POPUP | WS_VISIBLE,
            -3000,
            -3000,
            960,
            540,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        made.send(w.0 as isize).unwrap();
        let _ = closing.recv();
        let _ = DestroyWindow(w);
    });
    let window = window.recv().unwrap();
    // The list leaves out nevar's own windows, so name it directly.
    let source = Source {
        id: source_id(SourceKind::Window, window),
        kind: SourceKind::Window,
        name: "nevar paylaşım testi".into(),
        app: None,
        pid: None,
        width: 960,
        height: 540,
        primary: false,
    };
    let svc = a.service.clone();
    blocking(move || svc.share_source(source, Quality::default(), ScreenAudio::None)).unwrap();
    b.wait_for("A's screen shows up", |s| s.call.as_ref().is_some_and(|c| c.screens.len() == 1)).await;

    let frames: Arc<Mutex<Vec<VideoFrame>>> = Arc::default();
    let sink = frames.clone();
    b.service.set_video_sink(Some(Arc::new(move |_, f| sink.lock().unwrap().push(f))));
    b.service.watch_screen(&a_id, true);
    a.wait_for("B watching", |s| {
        s.call.as_ref().and_then(|c| c.my_screen.as_ref()).is_some_and(|m| m.viewers.len() == 1)
    })
    .await;
    for _ in 0..100 {
        if !frames.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    {
        let frames = frames.lock().unwrap();
        eprintln!("B got {} frames", frames.len());
        assert!(frames.first().is_some_and(|f| f.key), "the first frame B sees is a keyframe");
    }

    b.service.watch_screen(&a_id, false);
    a.wait_for("nobody watching", |s| {
        s.call.as_ref().and_then(|c| c.my_screen.as_ref()).is_some_and(|m| m.viewers.is_empty())
    })
    .await;
    a.service.stop_screen();
    b.wait_for("the screen is gone", |s| s.call.as_ref().is_some_and(|c| c.screens.is_empty())).await;
    close.send(()).unwrap();
    owner.join().unwrap();
}
