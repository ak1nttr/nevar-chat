// Dev-only fake backend, so the UI can be designed in a plain browser.
// Loaded only by `pnpm dev` outside Tauri. Pick a scene with
// `?scene=home|chat|call|music|call-home|overlay|menu|group|host|incoming|incoming-group|ringing|settings|empty|alone|update|
//   room|room-settings|new-room|room-call|room-alone|rooms`.

import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import type { AppState, CallStats, Devices, Message, Role, Room, RoomLine } from "../api";

const scene = new URLSearchParams(location.search).get("scene") ?? "home";
const overlayScene = scene === "overlay" || scene === "menu";

// Headless Edge won't open a window narrower than about 500px, so scripts/shot.sh passes the app's real
// window size as `?frame=380x660` and the app is drawn in a box of that size.
const frame = new URLSearchParams(location.search).get("frame")?.match(/^(\d+)x(\d+)$/);
if (frame) {
  const style = document.createElement("style");
  style.textContent = `html,body{background:#888}#root{width:${frame[1]}px;height:${frame[2]}px;overflow:hidden;background:var(--bg)}.app,.loading{height:100%!important}`;
  document.head.append(style);
}
// The overlay floats over a game: stand in a dark, busy backdrop for it.
if (overlayScene) {
  const style = document.createElement("style");
  style.textContent = `html,body{background:repeating-linear-gradient(135deg,#2a3b2f 0 40px,#3d4f3a 40px 80px)!important}#root{background:transparent!important}`;
  document.head.append(style);
}

const me = { id: "21cb7ffb12beccbafa316c0ac7e1289379009d52626a86df8e231316b1d06598", name: "Akın", online: true };
const friends = [
  { id: "cb72014711aa0e5c2b9d8f3e4a1b6c7d8e9f0a1b2c3d4e5f6a7b8c9d0e1f2a3b", name: "Emre", state: "friend", online: true },
  { id: "9a3f55e01b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e", name: "Selin Yıldız", state: "friend", online: true },
  { id: "4be81c0d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b", name: "Mert", state: "friend", online: false },
  { id: "e0c4d7a12b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e", name: "Deniz Kaya", state: "friend", online: false },
  { id: "77d1a9b03c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f", name: "İrem", state: "incoming", online: false },
  { id: "5f0e2c8a4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f1a", name: "Burak", state: "outgoing", online: false },
].map((f) => ({ inCall: false, unread: 0, ...f })) as AppState["contacts"];
// Selin is talking with someone else; Emre wrote while we were away.
friends[1].inCall = scene === "home";
friends[0].unread = scene === "home" || scene === "call-home" ? 2 : 0;
if (scene === "call-home") friends[0].inCall = true;
// Everyone is away.
if (scene === "alone") for (const f of friends) f.online = false;
// "host": the group call with the first person's menu open, as the call's host sees it.
if (scene === "host") setTimeout(() => document.querySelector<HTMLButtonElement>("button.lane-name")?.click(), 400);

const person = (f: { id: string; name: string }) => ({ id: f.id, name: f.name, volume: 1, silenced: false });
// Someone in the group call who isn't one of our friends, turned down a little.
const guest = { id: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90", name: "Kaan", volume: 0.7, silenced: false };

const minutesAgo = (m: number) => Date.now() - m * 60_000;
const messages: Message[] = [
  { key: "t1", fromMe: false, text: "akşam maç var, girecek misin?", atMs: minutesAgo(26 * 60) },
  { key: "m1", fromMe: true, text: "girerim, 9 gibi", atMs: minutesAgo(26 * 60 - 3) },
  { key: "t2", fromMe: false, text: "selam\nbugün de girelim mi?", atMs: minutesAgo(14) },
  { key: "t3", fromMe: false, text: "Selin de gelecekmiş", atMs: minutesAgo(13) },
  { key: "m2", fromMe: true, text: "olur, yarım saate bilgisayardayım", atMs: minutesAgo(2) },
];
let micTestOn = false;

const line = (kind: RoomLine["kind"], who: { id: string; name: string }, text: string, mins: number): RoomLine => ({
  key: `${kind}${mins}${who.id}`,
  kind,
  fromMe: who.id === me.id,
  authorId: who.id,
  author: who.id === me.id ? "Sen" : who.name,
  text,
  atMs: minutesAgo(mins),
});
const roomLines: RoomLine[] = [
  line("joined", guest, "", 25 * 60),
  line("message", friends[0], "bu akşam kim var?", 24 * 60),
  line("message", me, "ben varım 9 gibi", 24 * 60 - 2),
  line("message", guest, "ben de gelirim", 24 * 60 - 1),
  line("message", friends[0], "ranked mi normal mi", 40),
  line("message", friends[0], "bence normal açalım ısınana kadar", 39),
  line("message", guest, "olur, ses girdim bekliyorum", 12),
  line("left", friends[2], "", 5),
];

function callFor(scene: string): AppState["call"] {
  const call = {
    caller: null,
    members: [],
    ringing: [],
    sinceMs: null,
    sharing: scene === "music" ? "Spotify" : null,
    host: me.id as string | null,
    canModerate: true,
    room: null as string | null,
    roomName: null as string | null,
  };
  switch (scene) {
    case "room-call":
      return {
        ...call,
        phase: "active",
        members: [person(friends[0]), guest],
        sinceMs: Date.now() - 2_710_000,
        room: "1001",
        roomName: "Akşam oyunu",
        canModerate: false,
        host: friends[0].id,
      };
    case "room-alone":
      return { ...call, phase: "active", room: "1002", roomName: "Film gecesi", sinceMs: null };
    case "call":
    case "music":
    case "music-pick":
    case "call-home":
    case "overlay":
    case "menu":
      return { ...call, phase: "active", members: [person(friends[0])], sinceMs: Date.now() - 754_000, host: friends[0].id, canModerate: false };
    case "group":
    case "host":
      return {
        ...call,
        phase: "active",
        members: [{ ...person(friends[0]), silenced: scene === "host" }, person(friends[1]), guest],
        ringing: [person(friends[2])],
        sinceMs: Date.now() - 1_954_000,
      };
    case "incoming":
      return { ...call, phase: "incoming", caller: person(friends[1]) };
    case "incoming-group":
      return { ...call, phase: "incoming", caller: person(friends[1]), members: [person(friends[0]), guest] };
    case "ringing":
      return { ...call, phase: "outgoing", ringing: [person(friends[1])] };
    default:
      return null;
  }
}

const inRoom = scene === "room-call";
const member = (f: { id: string; name: string }, role: Role | null, online: boolean, here = false) => ({
  id: f.id,
  name: f.name,
  role,
  online,
  here,
  friend: f.id !== guest.id,
});
const rooms: Room[] = [
  {
    id: "1001",
    name: "Akşam oyunu",
    role: "moderator",
    invitedBy: null,
    members: [
      member(friends[0], "owner", true, true),
      member(me, "moderator", true, inRoom),
      member(guest, "member", true, true),
      member(friends[2], "member", false),
    ],
    invited: [member(friends[3], null, false)],
    notify: true,
    welcome: "Akşam 9'dan sonra burası oyun odası.\nKüfür serbest, toxic olmak yasak.",
    unread: 3,
  },
  {
    id: "1002",
    name: "Film gecesi",
    role: "owner",
    invitedBy: null,
    members: [member(me, "owner", true, scene === "room-alone"), member(friends[1], "member", true)],
    invited: [],
    notify: false,
    welcome: "",
    unread: 0,
  },
  {
    id: "1003",
    name: "Cuma CS",
    role: null,
    invitedBy: "Selin Yıldız",
    members: [member(friends[1], "owner", true)],
    invited: [],
    notify: false,
    welcome: "",
    unread: 0,
  },
];

const state: AppState = {
  me,
  contacts: scene === "empty" ? [] : friends,
  rooms: scene === "empty" || scene === "alone" ? [] : rooms,
  call: callFor(scene),
  settings: {
    mic: null,
    speakers: null,
    mode: "voiceActivity",
    push_to_talk_key: null,
    noise_suppression: true,
    echo_cancellation: true,
    auto_gain: true,
    output_volume: 1,
    shortcuts: {
      quick_menu: { ctrl: true, shift: true, alt: false, key: 0x20 },
      toggle_mute: { ctrl: true, shift: true, alt: false, key: 0x4d },
      toggle_deafen: { ctrl: true, shift: true, alt: false, key: 0x44 },
      toggle_overlay: { ctrl: true, shift: true, alt: false, key: 0x4f },
    },
    overlay: { enabled: overlayScene, corner: "topLeft", show_voice: true, show_messages: true },
    music_volume: 0.6,
    theme: "system",
    ambient_motion: true,
  },
  muted: false,
  deafened: false,
};

const devices: Devices = {
  inputs: ["Mikrofon (C-Media(R) Audio)", "Kulaklık (EarPods)"],
  outputs: ["LS24AG32x (NVIDIA High Definition Audio)", "Kulaklık (EarPods)", "Hoparlör (C-Media(R) Audio)"],
  defaultInput: "Kulaklık (EarPods)",
  defaultOutput: "Kulaklık (EarPods)",
};

/** Steady levels for screenshots: the first person is talking, the others and we are quiet. */
function stats(): CallStats {
  const t = Date.now() / 1000;
  const talk = (phase: number) => 0.06 + 0.03 * Math.sin(t * 9 + phase);
  const peers = (state.call?.members ?? []).map((m, i) => ({
    id: m.id,
    // The one who isn't our friend reaches us through a relay.
    route: (m.id === guest.id ? "relayed" : "direct") as "relayed" | "direct",
    pingMs: m.id === guest.id ? 48 : 6,
    musicLevel: scene === "music" && i === 0 ? 0.08 : 0,
    bufferMs: 20,
    lost: 0,
    recovered: 0,
    level: i === 0 ? talk(i) : 0.002,
  }));
  return {
    route: peers.some((p) => p.route === "relayed") ? "relayed" : "direct",
    pingMs: Math.max(6, ...peers.map((p) => p.pingMs)),
    bufferMs: 20,
    lost: 0,
    recovered: 0,
    micLevel: 0.004,
    speakerLevel: talk(0),
    transmitting: false,
    peers,
  };
}

mockWindows(overlayScene ? "overlay" : "main");
mockIPC(
  (cmd, args) => {
    switch (cmd) {
      case "get_state":
        return state;
      case "get_call_stats":
        return state.call?.phase === "active" ? stats() : null;
      case "list_devices":
        return devices;
      case "get_messages":
        return messages;
      case "get_room_messages":
        return (args as { room: string }).room === "1001" ? roomLines : [];
      case "send_room_message":
        roomLines.push(line("message", me, (args as { text: string }).text, 0));
        setTimeout(() => emit("state-changed"));
        return;
      case "send_message":
        messages.push({ key: `m${messages.length}`, fromMe: true, text: (args as { text: string }).text, atMs: Date.now() });
        return;
      case "start_mic_test":
        micTestOn = true;
        return;
      case "stop_mic_test":
        micTestOn = false;
        return;
      case "get_mic_test":
        return micTestOn ? { level: 0.05 + 0.03 * Math.sin(Date.now() / 120), transmitting: true } : null;
      case "plugin:app|version":
        return "0.2.1";
      case "plugin:updater|check":
        return scene === "update" ? { rid: 1, currentVersion: "0.2.1", version: "0.3.0", date: null, body: "", rawJson: {} } : null;
      case "set_settings":
        state.settings = (args as { settings: AppState["settings"] }).settings;
        setTimeout(() => emit("state-changed"));
        return;
      case "set_muted":
        state.muted = (args as { muted: boolean }).muted;
        return;
      case "music_apps":
        return [
          { pid: 1, name: "Spotify", active: true },
          { pid: 2, name: "Google Chrome", active: false },
          { pid: 3, name: "Steam", active: false },
        ];
      case "overlay_menu_open":
        return scene === "menu";
      case "set_deafened":
        state.deafened = (args as { deafened: boolean }).deafened;
        return;
      default:
        return null;
    }
  },
  { shouldMockEvents: true },
);
