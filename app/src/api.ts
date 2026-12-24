// Typed bridge to the Rust side. Shapes mirror nevar-core's service types.

import { Channel, invoke } from "@tauri-apps/api/core";

export type ContactState = "outgoing" | "incoming" | "friend" | "declined";
export type CallPhase = "outgoing" | "incoming" | "active";
export type Mode = "voiceActivity" | "pushToTalk" | "open";
export type Theme = "system" | "light" | "dark";

export interface Settings {
  mic: string | null;
  speakers: string | null;
  mode: Mode;
  push_to_talk_key: number | null;
  noise_suppression: boolean;
  echo_cancellation: boolean;
  auto_gain: boolean;
  output_volume: number;
  shortcuts: Shortcuts;
  overlay: OverlaySettings;
  /** How loud music others share plays: 0 to 1. */
  music_volume: number;
  /** "system" follows Windows. */
  theme: Theme;
  /** The pixel sharks behind the friend list. */
  ambient_motion: boolean;
  /** Friends see which game we're playing. */
  show_playing: boolean;
  /** Games never shown to friends, by name. */
  hidden_games: string[];
}

/** A key combination: a Windows virtual-key code (keyboard or mouse) plus modifiers. */
export interface Hotkey {
  ctrl: boolean;
  shift: boolean;
  alt: boolean;
  key: number;
}

export type ShortcutName = "quick_menu" | "toggle_mute" | "toggle_deafen" | "toggle_overlay";
export type Shortcuts = Record<ShortcutName, Hotkey | null>;

export type Corner = "topLeft" | "topRight" | "bottomLeft" | "bottomRight";

export interface OverlaySettings {
  enabled: boolean;
  corner: Corner;
  show_voice: boolean;
  show_messages: boolean;
}

/** Sent after a global shortcut changed something. */
export interface ShortcutUsed {
  shortcut: "quickMenu" | "toggleMute" | "toggleDeafen" | "toggleOverlay";
  on: boolean;
}

export interface Contact {
  id: string;
  name: string;
  state: ContactState;
  online: boolean;
  /** In a call (or being rung into one) right now. */
  inCall: boolean;
  /** Messages from them not read yet. */
  unread: number;
  /** They tried to reach us with a nevar too old to talk to. */
  outdated?: boolean;
  /** The game they're playing. */
  playing?: string | null;
}

export type Role = "owner" | "moderator" | "member";

export interface RoomMember {
  id: string;
  name: string;
  /** null while only invited. */
  role: Role | null;
  online: boolean;
  /** In the room's voice right now. */
  here: boolean;
  /** One of our friends. */
  friend: boolean;
  /** The game they're playing. */
  playing?: string | null;
}

/** A voice room that's always there: members walk in and out without ringing anyone. */
export interface Room {
  /** Too big for a JavaScript number, so a string. */
  id: string;
  name: string;
  /** null while we're only invited. */
  role: Role | null;
  /** Who invited us, while we haven't answered. */
  invitedBy: string | null;
  /** Owner first, then moderators, then everyone else. */
  members: RoomMember[];
  /** Invited and not answered yet. */
  invited: RoomMember[];
  /** We get a notification when someone goes in. */
  notify: boolean;
  /** Chat messages not read yet. */
  unread: number;
}

/** One line of a room's chat: a message, or someone coming or going. */
export interface RoomLine {
  key: string;
  kind: "message" | "joined" | "left" | "removed";
  /** We wrote it, or it's about us. */
  fromMe: boolean;
  authorId: string;
  /** "Sen" for us. */
  author: string;
  text: string;
  atMs: number;
  file: FileView | null;
}

export interface Person {
  id: string;
  name: string;
  /** How loud they play for us in calls: 1 as sent, 0 to 2. */
  volume: number;
  /** We host the call and turned their mic off; they haven't turned it back on. */
  silenced: boolean;
}

export interface Message {
  /** Unique within the chat. */
  key: string;
  fromMe: boolean;
  /** Ours, and they don't have it yet: it goes when you're both online. */
  waiting: boolean;
  text: string;
  atMs: number;
  file: FileView | null;
}

export type FileKind = "image" | "audio" | "video" | "file";

/** A file in a message, and how far along getting it is. */
export interface FileView {
  /** Names the file for downloading, opening and showing it. */
  hash: string;
  name: string;
  size: number;
  kind: FileKind;
  /** Small JPEG, base64, for images. */
  preview: string | null;
  width: number | null;
  height: number | null;
  /** "missing": not fetched yet; "failed": nobody online had it. */
  state: "ready" | "downloading" | "failed" | "missing";
  /** Bytes we have so far. */
  done: number;
  /** On disk, once it's here. */
  path: string | null;
}

/** Where a file goes: a friend's chat or a room's. */
export type ChatTarget = { to: string } | { room: string };

export interface MicTest {
  level: number;
  /** Whether this would go out in a call right now. */
  transmitting: boolean;
}

export interface CallInfo {
  phase: CallPhase;
  /** Who is ringing us (incoming calls only). */
  caller: Person | null;
  /** The people we're talking with. For an incoming call: who else is already in it. */
  members: Person[];
  /** People we rang into the call who haven't answered yet. */
  ringing: Person[];
  sinceMs: number | null;
  /** The app whose sound we share into the call. */
  sharing: string | null;
  /** Friend code of whoever runs the call (may be us). In a room, its owner. */
  host: string | null;
  /** We may silence people or take them out: we host the call, or manage the room. */
  canModerate: boolean;
  /** The room this is the voice of. */
  room: string | null;
  roomName: string | null;
  /** Others sharing their screen in the call. */
  screens: ScreenShare[];
  /** Our shared screen. */
  myScreen: MyScreen | null;
}

/** A screen or window that can be shared. */
export interface ScreenSource {
  /** Hand it back to share it. */
  id: string;
  kind: "screen" | "window";
  /** "Ekran 1", or the window's title. */
  name: string;
  /** The window's program, e.g. "chrome.exe". */
  app: string | null;
  width: number;
  height: number;
  primary: boolean;
}

/** How our screen is sent; changeable while sharing. */
export interface ScreenQuality {
  /** At most this tall; 0 keeps the original size. */
  maxHeight: number;
  fps: number;
  /** 0 picks one from the size and frame rate. */
  bitrateKbps: number;
  cursor: boolean;
}

export type ScreenAudioChoice = { kind: "none" } | { kind: "window" } | { kind: "app"; pid: number };

/** Someone else's shared screen. */
export interface ScreenShare {
  person: Person;
  title: string;
  audio: boolean;
  watching: boolean;
}

export interface MyScreen {
  title: string;
  audio: boolean;
  quality: ScreenQuality;
  viewers: Person[];
}

/** An app making sound, which can be shared into a call. */
export interface MusicApp {
  pid: number;
  name: string;
  /** Playing right now. */
  active: boolean;
}

export interface AppState {
  /** `playing`: the game running here, shown to friends or not. */
  me: { id: string; name: string; online: boolean; playing?: string | null };
  contacts: Contact[];
  /** Rooms we're in or invited to, by name. */
  rooms: Room[];
  call: CallInfo | null;
  settings: Settings;
  muted: boolean;
  deafened: boolean;
}

export interface CallStats {
  route: "direct" | "relayed" | "unknown";
  pingMs: number | null;
  bufferMs: number;
  lost: number;
  recovered: number;
  micLevel: number;
  speakerLevel: number;
  transmitting: boolean;
  peers: PeerStats[];
}

export interface PeerStats {
  id: string;
  route: "direct" | "relayed" | "unknown";
  pingMs: number | null;
  bufferMs: number;
  lost: number;
  recovered: number;
  /** Their voice as last played. */
  level: number;
  /** Music they share, as last played; 0 when they aren't sharing. */
  musicLevel: number;
}

export interface Devices {
  inputs: string[];
  outputs: string[];
  defaultInput: string | null;
  defaultOutput: string | null;
}

export type Notice =
  | { kind: "friendRequest"; name: string }
  | { kind: "friendAccepted"; name: string }
  | { kind: "callDeclined"; name: string }
  | { kind: "noAnswer"; name: string }
  | { kind: "missedCall"; name: string }
  | { kind: "connectionLost"; name: string }
  | { kind: "removed"; name: string }
  | { kind: "silenced"; name: string }
  | { kind: "unsilenced"; name: string }
  | { kind: "message"; from: string; name: string; text: string }
  | { kind: "roomInvite"; room: string; name: string; by: string }
  | { kind: "roomRemoved"; name: string }
  | { kind: "roomDeleted"; name: string }
  | { kind: "roomEntered"; room: string; name: string; who: string }
  | { kind: "screenEnded"; name: string }
  | { kind: "roomMessage"; room: string; name: string; who: string; text: string }
  | { kind: "error"; message: string };

export const api = {
  getState: () => invoke<AppState>("get_state"),
  getCallStats: () => invoke<CallStats | null>("get_call_stats"),
  listDevices: () => invoke<Devices>("list_devices"),
  setName: (name: string) => invoke<void>("set_name", { name }),
  setSettings: (settings: Settings) => invoke<void>("set_settings", { settings }),
  setMuted: (muted: boolean) => invoke<void>("set_muted", { muted }),
  setDeafened: (deafened: boolean) => invoke<void>("set_deafened", { deafened }),
  addFriend: (code: string) => invoke<void>("add_friend", { code }),
  acceptRequest: (id: string) => invoke<void>("accept_request", { id }),
  declineRequest: (id: string) => invoke<void>("decline_request", { id }),
  removeContact: (id: string) => invoke<void>("remove_contact", { id }),
  startCall: (id: string) => invoke<void>("start_call", { id }),
  acceptCall: () => invoke<void>("accept_call"),
  declineCall: () => invoke<void>("decline_call"),
  hangUp: () => invoke<void>("hang_up"),
  removeFromCall: (id: string) => invoke<void>("remove_from_call", { id }),
  silence: (id: string, on: boolean) => invoke<void>("silence", { id, on }),
  setVolume: (id: string, volume: number) => invoke<void>("set_volume", { id, volume }),
  sendMessage: (id: string, text: string) => invoke<void>("send_message", { id, text }),
  getMessages: (id: string) => invoke<Message[]>("get_messages", { id }),
  markRead: (id: string) => invoke<void>("mark_read", { id }),
  startMicTest: () => invoke<void>("start_mic_test"),
  stopMicTest: () => invoke<void>("stop_mic_test"),
  getMicTest: () => invoke<MicTest | null>("get_mic_test"),
  musicApps: () => invoke<MusicApp[]>("music_apps"),
  shareApp: (pid: number) => invoke<void>("share_app", { pid }),
  screenSources: () => invoke<ScreenSource[]>("screen_sources"),
  shareScreen: (source: string, quality: ScreenQuality, audio: ScreenAudioChoice) =>
    invoke<void>("share_screen", { source, quality, audio }),
  setScreenQuality: (quality: ScreenQuality) => invoke<void>("set_screen_quality", { quality }),
  stopScreen: () => invoke<void>("stop_screen"),
  watchScreen: (id: string, on: boolean) => invoke<void>("watch_screen", { id, on }),
  /** Frames of the screen we watch come to `channel` as raw bytes (see video.ts). */
  videoChannel: (channel: Channel<ArrayBuffer | number[]>) => invoke<void>("video_channel", { channel }),
  stopSharing: () => invoke<void>("stop_sharing"),
  pauseShortcuts: (paused: boolean) => invoke<void>("pause_shortcuts", { paused }),
  overlayHasContent: (has: boolean) => invoke<void>("overlay_has_content", { has }),
  overlayMenuOpen: () => invoke<boolean>("overlay_menu_open"),
  closeQuickMenu: () => invoke<void>("close_quick_menu"),
  openMain: () => invoke<void>("open_main"),
  createRoom: (name: string, invite: string[]) => invoke<string>("create_room", { name, invite }),
  inviteToRoom: (room: string, id: string) => invoke<void>("invite_to_room", { room, id }),
  answerRoomInvite: (room: string, accept: boolean) => invoke<void>("answer_room_invite", { room, accept }),
  removeFromRoom: (room: string, id: string) => invoke<void>("remove_from_room", { room, id }),
  setModerator: (room: string, id: string, on: boolean) => invoke<void>("set_moderator", { room, id, on }),
  renameRoom: (room: string, name: string) => invoke<void>("rename_room", { room, name }),
  leaveRoom: (room: string) => invoke<void>("leave_room", { room }),
  deleteRoom: (room: string) => invoke<void>("delete_room", { room }),
  joinRoom: (room: string) => invoke<void>("join_room", { room }),
  setRoomNotify: (room: string, on: boolean) => invoke<void>("set_room_notify", { room, on }),
  sendRoomMessage: (room: string, text: string) => invoke<void>("send_room_message", { room, text }),
  getRoomMessages: (room: string) => invoke<RoomLine[]>("get_room_messages", { room }),
  markRoomRead: (room: string) => invoke<void>("mark_room_read", { room }),
  pickFiles: () => invoke<string[]>("pick_files"),
  sendFiles: (target: ChatTarget, paths: string[], text = "") =>
    invoke<void>("send_files", { to: null, room: null, ...target, paths, text }),
  /** Bytes go as the raw request body; JSON would make a screenshot four times bigger. */
  sendPasted: (target: ChatTarget, bytes: Uint8Array, name: string) =>
    invoke<void>("send_pasted", bytes, {
      headers: { "x-name": name, ...("to" in target ? { "x-to": target.to } : { "x-room": target.room }) },
    }),
  downloadFile: (hash: string) => invoke<void>("download_file", { hash }),
  openFile: (hash: string) => invoke<void>("open_file", { hash }),
  revealFile: (hash: string) => invoke<void>("reveal_file", { hash }),
};

/** Turns backend error text into something to show the user, in Turkish. */
export function describeError(e: unknown): string {
  const text = String(e);
  const known: [string, string][] = [
    ["doesn't look like a friend code", "Bu bir arkadaş kodu gibi görünmüyor."],
    ["your own code", "Bu senin kendi kodun."],
    ["already friends", "Zaten arkadaşsınız."],
    ["already in a call", "Zaten bir görüşmedesin."],
    ["already in the call", "Zaten görüşmede."],
    ["answer or decline the incoming call first", "Önce gelen aramayı aç ya da reddet."],
    ["only message friends", "Sadece arkadaşlarına mesaj atabilirsin."],
    ["message is empty", "Mesaj boş."],
    ["is offline", "Arkadaşın şu an çevrimdışı."],
    ["only call friends", "Sadece arkadaşlarını arayabilirsin."],
    ["nobody is calling", "Seni arayan kimse yok."],
    ["name can't be empty", "İsim boş olamaz."],
    ["connection lost", "Bağlantı koptu."],
    ["only the one who started the call", "Bunu sadece görüşmeyi başlatan yapabilir."],
    ["isn't in the call", "O kişi artık görüşmede değil."],
    ["music can only be shared during a call", "Müzik sadece görüşme sırasında paylaşılabilir."],
    ["isn't making sound anymore", "O uygulama artık ses çıkarmıyor."],
    ["can't capture an app's sound", "Bu Windows sürümü uygulama sesini paylaşamıyor (Windows 10 2004 ve sonrası gerekir)."],
    ["refused to capture", "Windows bu uygulamanın sesini vermedi."],
    ["mic or speakers", "Mikrofon veya hoparlör açılamadı. Ayarlar'dan başka bir cihaz seç."],
    ["room name can't be empty", "Odaya bir isim ver."],
    ["you can only invite friends", "Sadece arkadaşlarını davet edebilirsin."],
    ["you can't do that in this room", "Bu odada buna yetkin yok."],
    ["you're not in that room", "Bu odanın üyesi değilsin."],
    ["the room is full", "Oda dolu: aynı anda en fazla 10 kişi konuşabilir."],
    ["leave the call you're in first", "Önce şu anki görüşmeden çık."],
    ["file is too large", "Dosya çok büyük: en fazla 2 GB gönderebilirsin."],
    ["that file has no usable name", "Bu dosyanın adı okunamadı."],
    ["that file isn't here yet", "Dosya henüz inmedi."],
    ["no such file", "Bu dosya artık sohbette yok."],
  ];
  return known.find(([needle]) => text.includes(needle))?.[1] ?? text;
}

export function describeNotice(n: Notice): string {
  switch (n.kind) {
    case "friendRequest":
      return `${n.name} sana arkadaşlık isteği gönderdi.`;
    case "friendAccepted":
      return `${n.name} arkadaşlık isteğini kabul etti.`;
    case "callDeclined":
      return `${n.name} şu an konuşamıyor.`;
    case "noAnswer":
      return `${n.name} cevap vermedi.`;
    case "missedCall":
      return `Cevapsız arama: ${n.name}`;
    case "connectionLost":
      return `${n.name} ile bağlantı koptu.`;
    case "removed":
      return `${n.name} seni görüşmeden çıkardı.`;
    case "silenced":
      return `${n.name} mikrofonunu kapattı. İstediğin zaman açabilirsin.`;
    case "unsilenced":
      return `${n.name} mikrofonunu geri açtı.`;
    case "message":
      return `${n.name}: ${n.text}`;
    case "roomInvite":
      return `${n.by} seni “${n.name}” odasına davet etti.`;
    case "roomRemoved":
      return `“${n.name}” odasından çıkarıldın.`;
    case "roomDeleted":
      return `“${n.name}” odası silindi.`;
    case "roomMessage":
      return `${n.name} · ${n.who}: ${n.text}`;
    case "roomEntered":
      return `${n.who} “${n.name}” odasına girdi.`;
    case "screenEnded":
      return `${n.name} ekran paylaşımını bitirdi.`;
    case "error":
      return describeError(n.message);
  }
}
