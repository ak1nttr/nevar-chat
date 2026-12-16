import { useEffect, useState } from "react";
import { api, AppState, describeError, Room, RoomLine, RoomMember } from "../api";
import { Playing, Rolling } from "./Bits";
import { Icon } from "./Icon";
import { MediaList, useDropFiles } from "./Files";
import { Composer, MessageList } from "./Messages";
import { TopBar } from "./Mark";
import { Group, Switch } from "./SettingsPage";

type Run = (p: Promise<unknown>) => void;

/** Goes into a room's voice, leaving whatever call we're in first. */
export function enterRoom(state: AppState, room: Room, run: Run) {
  if (state.call?.room === room.id) return;
  run(state.call ? api.hangUp().then(() => api.joinRoom(room.id)) : api.joinRoom(room.id));
}

/** Who's in a room's voice right now, as a short line. */
function hereLine(room: Room, me: string): string {
  const here = room.members.filter((m) => m.here);
  if (here.length === 0) return `boş · ${room.members.length} üye`;
  const names = here.map((m) => (m.id === me ? "sen" : m.name.split(" ")[0]));
  return names.length <= 3 ? names.join(", ") : `${names.slice(0, 2).join(", ")} +${names.length - 2}`;
}

interface ListProps {
  state: AppState;
  run: Run;
  onOpen: (id: string) => void;
  onNew: () => void;
}

/** On the home page: invitations, then every room with who's in it and a way in. */
export function RoomList({ state, run, onOpen, onNew }: ListProps) {
  const invites = state.rooms.filter((r) => r.role == null);
  const rooms = state.rooms.filter((r) => r.role != null);

  return (
    <section className="rooms-section">

      {invites.map((r) => (
        <div className="callout glass" key={r.id}>
          <p>
            {r.invitedBy ? <strong>{r.invitedBy}</strong> : "Biri"} seni <strong>{r.name}</strong> odasına davet etti.
          </p>
          <div className="callout-actions">
            <button className="btn primary" onClick={() => run(api.answerRoomInvite(r.id, true))}>
              Katıl
            </button>
            <button className="btn ghost" onClick={() => run(api.answerRoomInvite(r.id, false))}>
              Reddet
            </button>
          </div>
        </div>
      ))}

      {rooms.length === 0 && invites.length === 0 && (
        <p className="empty-note wide">
          Oda, kimseyi aramadan girip çıkabildiğiniz bir sesli sohbet. Her zaman açık durur.
        </p>
      )}
      {rooms.length > 0 && (
        <ul className="rooms glass">
          {rooms.map((r) => {
            const busy = r.members.some((m) => m.here);
            const mine = state.call?.room === r.id;
            return (
              <li className={busy ? "room-row busy" : "room-row"} key={r.id}>
                <button className="room-open" onClick={() => onOpen(r.id)} title={`${r.name} odasını aç`}>
                  <span className={busy ? "dot live" : "dot"} />
                  <span className="room-text">
                    <span className="row-name">{r.name}</span>
                    <span className="room-here">{hereLine(r, state.me.id)}</span>
                  </span>
                  {r.unread > 0 && <Rolling className="num unread room-unread" text={r.unread > 99 ? "99+" : String(r.unread)} />}
                </button>
                {mine ? (
                  <span className="row-note busy">içeridesin</span>
                ) : (
                  <button
                    className="row-btn"
                    onClick={() => enterRoom(state, r, run)}
                    disabled={state.call?.phase === "incoming"}
                    title={state.call ? "Görüşmeden çıkıp odanın sesine geç" : `${r.name} odasının sesine gir`}
                  >
                    {state.call ? "sese geç" : "sese gir"}
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      )}

      <button className="add glass new-room" onClick={onNew}>
        <Icon name="plus" size={16} />
        <span>Yeni oda kur</span>
      </button>
    </section>
  );
}

interface NewProps {
  state: AppState;
  onBack: () => void;
  onCreated: (id: string) => void;
  toast: (text: string) => void;
}

/** A name and which friends to invite. They're in once they accept. */
export function NewRoomPage({ state, onBack, onCreated, toast }: NewProps) {
  const [name, setName] = useState("");
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const friends = state.contacts
    .filter((c) => c.state === "friend")
    .sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name, "tr"));
  useEscape(onBack);

  const toggle = (id: string) =>
    setPicked((p) => {
      const next = new Set(p);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const create = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    setBusy(true);
    try {
      const id = await api.createRoom(name, [...picked]);
      if (picked.size > 0) toast("Davetler gitti. Kabul edenler odada görünecek.");
      onCreated(id);
    } catch (err) {
      toast(describeError(err));
      setBusy(false);
    }
  };

  return (
    <main className="screen settings">
      <TopBar />
      <form className="settings-body" onSubmit={create}>
        <button type="button" className="crumb" onClick={onBack} title="Geri (Esc)">
          <Icon name="back" size={14} />
          Arkadaşlar
        </button>
        <h1 className="title">Yeni oda</h1>

        <Group label="Adı">
          <input
            className="input"
            value={name}
            maxLength={32}
            autoFocus
            placeholder="örn. Akşam oyunu"
            onChange={(e) => setName(e.target.value)}
          />
        </Group>

        <Group label="Kimleri davet edelim?">
          {friends.length === 0 ? (
            <p className="hint">Önce arkadaş eklemen lazım. Odayı yine de kurup sonra davet edebilirsin.</p>
          ) : (
            friends.map((f) => (
              <label className="switch-row" key={f.id}>
                <span>
                  <strong>{f.name}</strong>
                  <small>{f.online ? "çevrimiçi" : "çevrimdışı, açınca daveti görür"}</small>
                </span>
                <input
                  type="checkbox"
                  className="switch"
                  checked={picked.has(f.id)}
                  onChange={() => toggle(f.id)}
                />
              </label>
            ))
          )}
        </Group>

        <div className="room-foot">
          <button className="btn primary" disabled={busy || !name.trim()}>
            Odayı kur
          </button>
        </div>
      </form>
    </main>
  );
}

interface PageProps {
  state: AppState;
  id: string;
  onBack: () => void;
  toast: (text: string) => void;
}

const ROLE_NOTE: Record<string, string> = { owner: "kurucu", moderator: "moderatör" };

/** A room's chat, wherever it's shown: its own page, or under a call in its voice. */
export function RoomChatPanel({ room, toast }: { room: Room; toast: (text: string) => void }) {
  const lines = useRoomLines(room);
  const dropping = useDropFiles({ room: room.id }, toast);

  useEffect(() => {
    if (room.unread > 0) api.markRoomRead(room.id).catch(() => {});
  }, [room.unread, room.id]);

  return (
    <div className="chat-panel">
      <MessageList
        lines={lines}
        toast={toast}
        empty="Henüz mesaj yok. Yazdıkların odadaki herkese gider; o an kapalı olanlar açınca alır."
      />
      <Composer
        onSend={(text) =>
          api.sendRoomMessage(room.id, text).catch((e) => {
            toast(describeError(e));
            throw e;
          })
        }
        placeholder={`${room.name} odasına yaz`}
        target={{ room: room.id }}
        toast={toast}
      />
      {dropping && <div className="drop-hint">Bırak, odaya gönderilsin</div>}
    </div>
  );
}

/** A room's chat lines, refetched whenever the room changes (a new message moves its unread count). */
function useRoomLines(room: Room): RoomLine[] {
  const [lines, setLines] = useState<RoomLine[]>([]);
  useEffect(() => {
    api.getRoomMessages(room.id).then(setLines).catch(() => {});
  }, [room]);
  return lines;
}

/** Everything shared in a room's chat. */
function RoomMedia({ room, run }: { room: Room; run: Run }) {
  const lines = useRoomLines(room);
  const items = lines.flatMap((l) => (l.file ? [{ file: l.file, author: l.author, atMs: l.atMs }] : []));
  return <MediaList items={items} run={run} />;
}

interface ChannelProps {
  state: AppState;
  id: string;
  onBack: () => void;
  onSettings: () => void;
  toast: (text: string) => void;
}

type RoomTab = "chat" | "members" | "media";

/** A room is a channel: who's talking in it and a way into its voice, then its chat or its members. */
export function RoomPage({ state, id, onBack, onSettings, toast }: ChannelProps) {
  const room = state.rooms.find((r) => r.id === id);
  const [tab, setTab] = useState<RoomTab>(firstRoomTab());
  const run: Run = (p) => p.catch((e) => toast(describeError(e)));
  useEscape(onBack);

  // Gone: we left, were removed, or it was deleted.
  useEffect(() => {
    if (!room || room.role == null) onBack();
  }, [room, onBack]);
  if (!room || room.role == null) return null;

  const mine = state.call?.room === room.id;
  const here = room.members.filter((m) => m.here);

  return (
    <main className="screen chat room-channel">
      <TopBar>
        <button className="icon-btn" onClick={onSettings} title="Oda ayarları" aria-label="Oda ayarları">
          <Icon name="settings" size={16} />
        </button>
      </TopBar>

      <div className="chat-head">
        <button className="crumb" onClick={onBack} title="Geri (Esc)">
          <Icon name="back" size={14} />
          Odalar
        </button>
        <h1 className="title">{room.name}</h1>
        <div className="voice-strip">
          <span className={here.length > 0 ? "dot live" : "dot"} />
          <span className="voice-who">
            {here.length === 0
              ? "seste kimse yok"
              : `seste: ${here.map((m) => (m.id === state.me.id ? "sen" : m.name.split(" ")[0])).join(", ")}`}
          </span>
          {mine ? (
            <button className="row-btn" onClick={() => run(api.hangUp())}>
              sesten çık
            </button>
          ) : (
            <button
              className="row-btn live"
              onClick={() => enterRoom(state, room, run)}
              disabled={state.call?.phase === "incoming"}
              title={state.call ? "Görüşmeden çıkıp odanın sesine geç" : "Odanın sesine gir"}
            >
              {state.call ? "sese geç" : "sese gir"}
            </button>
          )}
        </div>
        <nav className="segmented room-tabs" role="tablist" aria-label="Oda">
          <button role="tab" aria-selected={tab === "chat"} className={tab === "chat" ? "selected" : ""} onClick={() => setTab("chat")}>
            Sohbet
          </button>
          <button
            role="tab"
            aria-selected={tab === "members"}
            className={tab === "members" ? "selected" : ""}
            onClick={() => setTab("members")}
          >
            Üyeler · {room.members.length}
          </button>
          <button role="tab" aria-selected={tab === "media"} className={tab === "media" ? "selected" : ""} onClick={() => setTab("media")}>
            Medya
          </button>
        </nav>
      </div>

      {tab === "chat" ? (
        <RoomChatPanel room={room} toast={toast} />
      ) : tab === "members" ? (
        <div className="room-members">
          <RoomMembers state={state} room={room} run={run} />
        </div>
      ) : (
        <div className="room-members">
          <RoomMedia room={room} run={run} />
        </div>
      )}
    </main>
  );
}

/** Everyone in the room and who's invited; whoever manages it invites and removes people here. */
function RoomMembers({ state, room, run }: { state: AppState; room: Room; run: Run }) {
  const [inviting, setInviting] = useState(false);
  const owner = room.role === "owner";
  const manages = owner || room.role === "moderator";
  const taken = new Set([...room.members, ...room.invited].map((m) => m.id));
  const candidates = state.contacts.filter((c) => c.state === "friend" && !taken.has(c.id));

  return (
    <>
      <ul className="friends glass">
        {room.members.map((m) => (
          <MemberRow key={m.id} room={room} member={m} me={state.me.id} owner={owner} manages={manages} run={run} />
        ))}
        {room.invited.map((m) => (
          <li className="row offline" key={m.id}>
            <span className="dot" />
            <span className="row-name">{m.name}</span>
            {manages && (
              <button
                className="icon-btn reveal"
                title="Daveti geri çek"
                aria-label={`${m.name} davetini geri çek`}
                onClick={() => run(api.removeFromRoom(room.id, m.id))}
              >
                <Icon name="close" size={14} />
              </button>
            )}
            <span className="row-note">davetli</span>
          </li>
        ))}
      </ul>
      {manages &&
        (inviting ? (
          <div className="invite-list glass">
            {candidates.length === 0 ? (
              <p className="picker-empty">Davet edilecek başka arkadaşın yok.</p>
            ) : (
              candidates.map((c) => (
                <button
                  key={c.id}
                  className="picker-row"
                  onClick={() => {
                    run(api.inviteToRoom(room.id, c.id));
                    if (candidates.length === 1) setInviting(false);
                  }}
                >
                  <span className={c.online ? "dot online" : "dot"} />
                  <span className="picker-name">{c.name}</span>
                  <span className="picker-action">Davet et</span>
                </button>
              ))
            )}
          </div>
        ) : (
          <button className="btn ghost invite-btn" onClick={() => setInviting(true)}>
            <Icon name="userPlus" size={16} />
            Arkadaş davet et
          </button>
        ))}
    </>
  );
}

/** A room's settings: its name, notifications, and leaving or deleting it. */
export function RoomSettingsPage({ state, id, onBack, toast }: PageProps) {
  const room = state.rooms.find((r) => r.id === id);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<"leave" | "delete" | null>(null);
  const run: Run = (p) => p.catch((e) => toast(describeError(e)));
  useEscape(onBack);

  // Gone: we left, were removed, or it was deleted.
  useEffect(() => {
    if (!room) onBack();
  }, [room, onBack]);
  if (!room) return null;

  const owner = room.role === "owner";
  const here = room.members.filter((m) => m.here).length;

  const saveName = () => {
    if (renaming != null && renaming.trim() && renaming.trim() !== room.name) run(api.renameRoom(room.id, renaming));
    setRenaming(null);
  };

  return (
    <main className="screen settings room-page">
      <TopBar />
      <div className="settings-body">
        <button className="crumb" onClick={onBack} title="Geri (Esc)">
          <Icon name="back" size={14} />
          Oda
        </button>
        <p className="kicker room-kicker">
          <span className={here > 0 ? "dot live" : "dot"} />
          oda ayarları · <Rolling className="num" text={String(room.members.length)} /> üye
        </p>
        {renaming != null ? (
          <input
            className="input title-input"
            value={renaming}
            maxLength={32}
            autoFocus
            onChange={(e) => setRenaming(e.target.value)}
            onBlur={saveName}
            onKeyDown={(e) => {
              if (e.key === "Enter") saveName();
              if (e.key === "Escape") {
                e.stopPropagation();
                setRenaming(null);
              }
            }}
          />
        ) : owner ? (
          <button className="title room-title editable" onClick={() => setRenaming(room.name)} title="Adını değiştir">
            {room.name}
          </button>
        ) : (
          <h1 className="title room-title">{room.name}</h1>
        )}
        {owner && renaming == null && <p className="hint">Adını değiştirmek için üstüne tıkla.</p>}

        <Group label="Bildirim">
          <Switch
            label="Biri girince haber ver"
            hint="Sen odada değilken biri sese girerse Windows bildirimi gelir."
            checked={room.notify}
            onChange={(on) => run(api.setRoomNotify(room.id, on))}
          />
        </Group>

        <div className="room-foot">
          {confirm ? (
            <div className="row confirm">
              <span className="row-name">
                {confirm === "delete" ? "Oda herkes için silinsin mi?" : "Odadan ayrılmak istiyor musun?"}
              </span>
              <button
                className="btn danger"
                onClick={() => run(confirm === "delete" ? api.deleteRoom(room.id) : api.leaveRoom(room.id))}
              >
                {confirm === "delete" ? "Sil" : "Ayrıl"}
              </button>
              <button className="btn ghost" onClick={() => setConfirm(null)}>
                Vazgeç
              </button>
            </div>
          ) : owner ? (
            <button className="link danger-text" onClick={() => setConfirm("delete")}>
              Odayı sil
            </button>
          ) : (
            <button className="link danger-text" onClick={() => setConfirm("leave")}>
              Odadan ayrıl
            </button>
          )}
        </div>
      </div>
    </main>
  );
}

interface MemberRowProps {
  room: Room;
  member: RoomMember;
  me: string;
  owner: boolean;
  manages: boolean;
  run: Run;
}

function MemberRow({ room, member: m, me, owner, manages, run }: MemberRowProps) {
  const [menu, setMenu] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const isMe = m.id === me;
  // Nobody touches the owner; moderators can't hand out roles.
  const canAct = !isMe && m.role !== "owner" && manages;

  if (confirmRemove) {
    return (
      <li className="row confirm">
        <span className="row-name">{m.name} odadan çıkarılsın mı?</span>
        <button className="btn danger" onClick={() => run(api.removeFromRoom(room.id, m.id))}>
          Çıkar
        </button>
        <button className="btn ghost" onClick={() => setConfirmRemove(false)}>
          Vazgeç
        </button>
      </li>
    );
  }

  return (
    <li className={m.online ? "row member" : "row member offline"}>
      <span className={m.here ? "dot live" : m.online ? "dot on" : "dot"} />
      <span className="row-name">{isMe ? `${m.name} (sen)` : m.name}</span>
      {canAct && (
        <button className="icon-btn reveal" onClick={() => setMenu(!menu)} title="Yönet" aria-label={`${m.name}: yönet`} aria-expanded={menu}>
          <Icon name="settings" size={14} />
        </button>
      )}
      {m.role && ROLE_NOTE[m.role] && <span className="row-note role">{ROLE_NOTE[m.role]}</span>}
      {m.here ? (
        <Playing game={m.playing} lead="içeride" live />
      ) : m.online && m.playing ? (
        <Playing game={m.playing} />
      ) : null}
      {menu && canAct && (
        <div className="member-menu">
          {owner && (
            <button
              className="btn ghost"
              onClick={() => {
                setMenu(false);
                run(api.setModerator(room.id, m.id, m.role !== "moderator"));
              }}
            >
              {m.role === "moderator" ? "Moderatörlüğü al" : "Moderatör yap"}
            </button>
          )}
          <button
            className="btn ghost danger-text"
            onClick={() => {
              setMenu(false);
              setConfirmRemove(true);
            }}
          >
            Odadan çıkar
          </button>
        </div>
      )}
    </li>
  );
}

/** `?scene=room-members` and `?scene=room-media` open those tabs (used by the dev mock). */
function firstRoomTab(): RoomTab {
  const scene = new URLSearchParams(location.search).get("scene");
  return scene === "room-members" ? "members" : scene === "room-media" ? "media" : "chat";
}

function useEscape(onEscape: () => void) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onEscape();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onEscape]);
}
