import { useState } from "react";
import { api, AppState, Contact, describeError } from "../api";
import { Ambient } from "./Ambient";
import { Loader, Playing, Rolling } from "./Bits";
import { Icon } from "./Icon";
import { TopBar } from "./Mark";
import { RoomList } from "./Rooms";

interface Props {
  state: AppState;
  onSettings: () => void;
  onChat: (id: string) => void;
  onRoom: (id: string) => void;
  onNewRoom: () => void;
  /** Which half is showing; kept by the app so coming back lands on the same one. */
  tab: HomeTab;
  onTab: (tab: HomeTab) => void;
  toast: (text: string) => void;
}

export type HomeTab = "friends" | "rooms";

/** The page you see when not in a call: friends or rooms, one at a time, and your code. */
export function Home({ state, onSettings, onChat, onRoom, onNewRoom, tab, onTab, toast }: Props) {
  const { me, contacts } = state;
  const byName = (a: Contact, b: Contact) => a.name.localeCompare(b.name, "tr");
  const friends = contacts.filter((c) => c.state === "friend");
  const online = friends.filter((c) => c.online).sort(byName);
  const offline = friends.filter((c) => !c.online).sort(byName);
  const incoming = contacts.filter((c) => c.state === "incoming");
  const outgoing = contacts.filter((c) => c.state === "outgoing").sort(byName);
  const run = (p: Promise<unknown>) => p.catch((e) => toast(describeError(e)));
  // Something waiting on the tab that isn't showing gets a dot.
  const friendsNews = incoming.length > 0 || friends.some((c) => c.unread > 0);
  const roomsLive = state.rooms.some((r) => r.role != null && r.members.some((m) => m.here && m.id !== me.id));
  const roomsNews = state.rooms.some((r) => r.role == null) || roomsLive;
  const inRooms = new Set(state.rooms.flatMap((r) => r.members.filter((m) => m.here).map((m) => m.id))).size;

  return (
    <main className="screen home">
      <Ambient sharks={state.settings.ambient_motion} />
      <TopBar>
        <button className="icon-btn" onClick={onSettings} title="Ayarlar" aria-label="Ayarlar">
          <Icon name="settings" size={16} />
        </button>
      </TopBar>

      <div className="home-body">
        <nav className="segmented home-tabs" role="tablist" aria-label="Ana sayfa">
          {(
            [
              ["friends", "Giriş", friendsNews, false],
              ["rooms", "Odalar", roomsNews, roomsLive],
            ] as [HomeTab, string, boolean, boolean][]
          ).map(([key, label, news, live]) => (
            <button
              key={key}
              role="tab"
              aria-selected={tab === key}
              className={tab === key ? "selected" : ""}
              onClick={() => onTab(key)}
            >
              {label}
              {tab !== key && news && <span className={live ? "tab-dot live" : "tab-dot"} aria-label="yeni" />}
            </button>
          ))}
        </nav>

        <header className="page-head">
          <p className="kicker">
            {me.online ? (
              <>
                <span className="dot on" />
                {tab === "friends" ? (
                  <>
                    bağlı · <Rolling className="num" text={String(online.length)} /> çevrimiçi
                  </>
                ) : (
                  <>
                    bağlı · <Rolling className="num" text={String(inRooms)} /> kişi odada
                  </>
                )}
              </>
            ) : (
              <>
                <Loader />
                bağlanıyor
              </>
            )}
          </p>
          <h1 className="title">{tab === "friends" ? "Arkadaşlar" : "Odalar"}</h1>
        </header>

        {tab === "rooms" ? (
          <RoomList state={state} run={run} onOpen={onRoom} onNew={onNewRoom} />
        ) : (
          <>

        {incoming.map((c) => (
          <div className="callout glass" key={c.id}>
            <p>
              <strong>{c.name}</strong> seni arkadaş olarak eklemek istiyor.
            </p>
            <div className="callout-actions">
              <button className="btn primary" onClick={() => run(api.acceptRequest(c.id))}>
                Kabul et
              </button>
              <button className="btn ghost" onClick={() => run(api.declineRequest(c.id))}>
                Reddet
              </button>
            </div>
          </div>
        ))}

        {me.online && friends.length > 0 && online.length === 0 && (
          <p className="empty-note">şu an kimse çevrimiçi değil</p>
        )}

        {friends.length + outgoing.length === 0 ? (
          <p className="empty-note wide">
            Henüz arkadaşın yok. Aşağıdaki kodunu bir arkadaşına gönder, onun kodunu da buraya yapıştır.
          </p>
        ) : (
          <ul className="friends glass">
            {[...online, ...offline].map((c) => (
              <FriendRow
                key={c.id}
                contact={c}
                inCall={state.call?.phase === "active"}
                callBusy={state.call != null && state.call.phase !== "active"}
                run={run}
                onChat={() => onChat(c.id)}
              />
            ))}
            {outgoing.map((c) => (
              <li className="row offline" key={c.id}>
                <span className="dot" />
                <span className="row-name">{c.name}</span>
                <button
                  className="icon-btn reveal"
                  title="İsteği geri çek"
                  aria-label={`${c.name} isteğini geri çek`}
                  onClick={() => run(api.removeContact(c.id))}
                >
                  <Icon name="close" size={14} />
                </button>
                <span className="row-note">yanıt bekleniyor</span>
              </li>
            ))}
          </ul>
        )}

        <AddFriend toast={toast} />
          </>
        )}
      </div>

      <MyCode id={me.id} />
    </main>
  );
}

interface FriendRowProps {
  contact: Contact;
  /** We're in a live call, so calling adds them to it. */
  inCall: boolean;
  /** A call is ringing (either way), so no new calls can start. */
  callBusy: boolean;
  run: (p: Promise<unknown>) => void;
  onChat: () => void;
}

function FriendRow({ contact: c, inCall, callBusy, run, onChat }: FriendRowProps) {
  const [confirmRemove, setConfirmRemove] = useState(false);

  if (confirmRemove) {
    return (
      <li className="row confirm">
        <span className="row-name">{c.name} silinsin mi?</span>
        <button className="btn danger" onClick={() => run(api.removeContact(c.id))}>
          Sil
        </button>
        <button className="btn ghost" onClick={() => setConfirmRemove(false)}>
          Vazgeç
        </button>
      </li>
    );
  }

  // In a live call, calling a friend rings them into it.
  const callAction = inCall ? "add" : "call";

  return (
    <li className={c.online ? "row" : "row offline"}>
      <span className={c.online ? "dot on" : "dot"} />
      <span className="row-name">{c.name}</span>
      <button
        className="icon-btn reveal"
        title="Arkadaşlıktan çıkar"
        aria-label={`${c.name} arkadaşlıktan çıkar`}
        onClick={() => setConfirmRemove(true)}
      >
        <Icon name="close" size={14} />
      </button>
      {c.online && c.inCall ? (
        <Playing game={c.playing} lead="görüşmede" live />
      ) : c.online && c.playing ? (
        <Playing game={c.playing} />
      ) : !c.online && c.outdated ? (
        <span className="row-note warn" title="Eski bir nevar kullanıyor; güncelleyince konuşabilirsiniz">
          eski sürüm
        </span>
      ) : !c.online ? (
        <span className="row-note">çevrimdışı</span>
      ) : null}
      {c.online && !c.inCall && (
        <button
          className="row-btn"
          onClick={() => run(api.startCall(c.id))}
          disabled={callBusy}
          title={callAction === "add" ? `${c.name} kişisini görüşmeye ekle` : `${c.name} kişisini ara`}
          aria-label={callAction === "add" ? `${c.name} kişisini görüşmeye ekle` : `${c.name} kişisini ara`}
        >
          {callAction === "add" ? "ekle" : "ara"}
        </button>
      )}
      <button
        className="row-btn square"
        onClick={onChat}
        title={`${c.name} ile mesajlaş`}
        aria-label={c.unread > 0 ? `${c.name} ile mesajlaş, ${c.unread} okunmamış` : `${c.name} ile mesajlaş`}
      >
        <Icon name="message" size={15} />
        {c.unread > 0 && <Rolling className="num unread" text={c.unread > 99 ? "99+" : String(c.unread)} />}
      </button>
    </li>
  );
}

/** Always open: paste a code, press Enter. */
function AddFriend({ toast }: { toast: (text: string) => void }) {
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!code.trim()) return;
    setBusy(true);
    try {
      await api.addFriend(code);
      setCode("");
      toast("İstek gönderildi. Kabul edince listende görünecek.");
    } catch (err) {
      toast(describeError(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="add glass" onSubmit={submit}>
      <Icon name="plus" size={16} />
      <input
        className="add-input"
        value={code}
        onChange={(e) => setCode(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && setCode("")}
        placeholder="Arkadaşının kodunu yapıştır"
        aria-label="Arkadaşının kodu"
        spellCheck={false}
      />
      {!code && <span className="add-hint">↵ ekle</span>}
      <button className="send" disabled={busy || !code.trim()} title="Arkadaş ekle" aria-label="Arkadaş ekle">
        <Icon name="send" size={16} />
      </button>
    </form>
  );
}

function MyCode({ id }: { id: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    await navigator.clipboard.writeText(id);
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };
  return (
    <footer className="my-code">
      <span className="my-code-label">senin kodun</span>
      <code title={id}>
        {id.slice(0, 8)}…{id.slice(-8)}
      </code>
      <button className="my-code-copy" onClick={copy}>
        {copied ? "kopyalandı" : "kopyala"}
      </button>
    </footer>
  );
}
