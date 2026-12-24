//! Sending a screen to someone whose path is too slow for it: a relay on this computer that
//! lets only so much through, like the public ones do. The picture has to keep coming and
//! stay close to live, and the voice must not drown in it.
//! `cargo test -p nevar-core --test slow_viewer -- --nocapture`

use std::{
    net::Ipv4Addr,
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode, RelayUrl,
    endpoint::{Connection, presets},
};
use iroh_relay::server::{ClientRateLimit, RelayConfig, Server, ServerConfig};
use nevar_core::screen::{
    transport::{Fanout, Signal, receive},
    wire::VideoFrame,
};

const ALPN: &[u8] = b"slow-viewer";
const FPS: u32 = 30;

/// What the viewer saw: when each frame was made, how late it came, whether it was a keyframe.
#[derive(Default)]
struct Seen {
    frames: Vec<(Duration, Duration, u32, bool)>,
    voice: Vec<(Duration, Duration)>,
}

fn url(relay: &Server) -> RelayUrl {
    format!("http://{}", relay.http_addr().unwrap()).parse().unwrap()
}

async fn endpoint(relay: &Server) -> Endpoint {
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::custom([url(relay)]))
        .clear_ip_transports()
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    endpoint.online().await;
    endpoint
}

/// Shares a made-up screen for `time` over a relay that takes `limit` bits per second from
/// each side; the encoder would like to send `wanted`.
async fn share_over(limit: u32, wanted: u32, time: Duration) -> Seen {
    let mut relay = RelayConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.limits.client_rx = Some(ClientRateLimit::new(NonZeroU32::new(limit / 8).unwrap()));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    let relay = Server::spawn(config).await.unwrap();
    let (sharer, viewer) = tokio::join!(endpoint(&relay), endpoint(&relay));
    let to = EndpointAddr::new(viewer.id()).with_relay_url(url(&relay));
    let (out, incoming): (Connection, Connection) = tokio::join!(
        async { sharer.connect(to, ALPN).await.unwrap() },
        async { viewer.accept().await.unwrap().await.unwrap() },
    );

    let started = Instant::now();
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let sink = seen.clone();
    let video = tokio::spawn(receive(incoming.clone(), move |f| {
        let made = Duration::from_micros(f.at_us);
        sink.lock().unwrap().frames.push((made, started.elapsed().saturating_sub(made), f.seq, f.key));
    }));
    let sink = seen.clone();
    let voice = tokio::spawn(async move {
        while let Ok(d) = incoming.read_datagram().await {
            let made = Duration::from_micros(u64::from_le_bytes(d[..8].try_into().unwrap()));
            sink.lock().unwrap().voice.push((made, started.elapsed().saturating_sub(made)));
        }
    });

    // What the sharer was asked to do: (a keyframe is owed, the limit).
    let asked = Arc::new(Mutex::new((true, None::<u32>)));
    let on_signal = asked.clone();
    let fanout = Fanout::new(tokio::runtime::Handle::current(), move |s| match s {
        Signal::Keyframe => on_signal.lock().unwrap().0 = true,
        Signal::Cap(cap) => on_signal.lock().unwrap().1 = cap,
    });
    fanout.add(viewer.id(), out.clone());
    let talk = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        loop {
            tick.tick().await;
            let mut packet = vec![0u8; 100]; // Opus at 40 kbps.
            packet[..8].copy_from_slice(&(started.elapsed().as_micros() as u64).to_le_bytes());
            let _ = out.send_datagram(packet.into());
        }
    });
    let mut tick = tokio::time::interval(Duration::from_secs(1) / FPS);
    let mut seq = 0;
    while started.elapsed() < time {
        tick.tick().await;
        let (key, cap) = {
            let mut asked = asked.lock().unwrap();
            (std::mem::take(&mut asked.0), asked.1)
        };
        let frame = cap.map_or(wanted, |c| c.min(wanted)) / 8 / FPS;
        seq += 1;
        let data = vec![7u8; frame as usize * if key { 6 } else { 1 }];
        let at_us = started.elapsed().as_micros() as u64;
        fanout.send(VideoFrame { seq, key, at_us, width: 1920, height: 1080, data });
    }
    talk.abort();
    video.abort();
    voice.abort();
    drop(fanout);
    std::mem::take(&mut *seen.lock().unwrap())
}

/// The frames a viewer could show: each keyframe and what follows it without a gap.
fn shown(seen: &Seen) -> Vec<(Duration, Duration)> {
    let mut next = None;
    let mut out = vec![];
    for &(made, delay, seq, key) in &seen.frames {
        if key || next == Some(seq) {
            next = Some(seq + 1);
            out.push((made, delay));
        }
    }
    out
}

fn worst(delays: impl Iterator<Item = Duration>, share: f64) -> Duration {
    let mut d: Vec<_> = delays.collect();
    d.sort();
    d.get(((d.len() as f64 * share) as usize).min(d.len().saturating_sub(1))).copied().unwrap_or(Duration::MAX)
}

fn report(name: &str, seen: &Seen, time: Duration) -> (Vec<(Duration, Duration)>, Duration, Duration, Duration) {
    let shown = shown(seen);
    // The longest the picture stood still: between arrivals, and up to the end.
    let mut arrivals: Vec<_> = shown.iter().map(|(made, delay)| *made + *delay).collect();
    arrivals.push(time.max(arrivals.last().copied().unwrap_or_default()));
    let still = arrivals.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(time);
    let late = worst(shown.iter().map(|s| s.1), 0.95);
    let voice = worst(seen.voice.iter().map(|s| s.1), 0.95);
    eprintln!(
        "{name}: {} frames came, {} shown ({} keyframes); delay median {:?}, 95% {late:?}, max {:?}; stood still at most {still:?}; voice median {:?}, 95% {voice:?}, {} packets",
        seen.frames.len(),
        shown.len(),
        seen.frames.iter().filter(|f| f.3).count(),
        worst(shown.iter().map(|s| s.1), 0.5),
        worst(shown.iter().map(|s| s.1), 1.0),
        worst(seen.voice.iter().map(|s| s.1), 0.5),
        seen.voice.len(),
    );
    (shown, late, still, voice)
}

#[tokio::test(flavor = "multi_thread")]
async fn stays_live_on_a_slow_path() {
    let time = Duration::from_secs(30);
    let (roomy, tight, awful) = tokio::join!(
        share_over(20_000_000, 2_000_000, time),
        share_over(1_500_000, 8_000_000, time),
        share_over(600_000, 8_000_000, time),
    );
    let (frames, late, ..) = report("roomy", &roomy, time);
    assert!(frames.len() > 850, "nothing is dropped when the path is fine");
    assert!(late < Duration::from_millis(300));
    let (frames, late, still, voice) = report("tight", &tight, time);
    assert!(frames.len() > 400, "the picture keeps moving");
    assert!(late < Duration::from_millis(1500) && still < Duration::from_secs(4) && voice < Duration::from_secs(1));
    let (frames, late, still, voice) = report("awful", &awful, time);
    assert!(frames.len() > 100, "even here something shows");
    assert!(late < Duration::from_secs(3) && still < Duration::from_secs(8) && voice < Duration::from_millis(1500));
}
