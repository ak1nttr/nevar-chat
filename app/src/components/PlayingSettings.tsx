// Settings > Oyun durumu: whether friends see the game we're playing, and which games never show.
import { Settings } from "../api";
import { Group, Switch } from "./SettingsPage";

interface Props {
  settings: Settings;
  /** The game running here, as nevar sees it. */
  playing?: string | null;
  update: (patch: Partial<Settings>) => void;
}

export function PlayingSettings({ settings, playing, update }: Props) {
  const hidden = settings.hidden_games;
  const isHidden = (game: string) => hidden.some((h) => h.toLowerCase() === game.toLowerCase());
  const hide = (game: string) => update({ hidden_games: [...hidden, game] });
  const show = (game: string) => update({ hidden_games: hidden.filter((h) => h.toLowerCase() !== game.toLowerCase()) });

  return (
    <Group label="Oyun durumu">
      <Switch
        label="Oynadığım oyunu göster"
        hint="Arkadaşların ve oda üyelerin hangi oyunda olduğunu görür. Yalnızca oyunlar; tarayıcı gibi başka uygulamalar asla görünmez."
        checked={settings.show_playing}
        onChange={(show_playing) => update({ show_playing })}
      />
      {settings.show_playing && (
        <ul className="friends glass">
          {playing ? (
            <li className="row">
              <span className="dot on" />
              <span className="row-name">{playing}</span>
              <span className="row-note">{isHidden(playing) ? "gizli" : "şu an görünüyor"}</span>
              <button className="row-btn" onClick={() => (isHidden(playing) ? show(playing) : hide(playing))}>
                {isHidden(playing) ? "göster" : "gizle"}
              </button>
            </li>
          ) : (
            <li className="row offline">
              <span className="row-name">Şu an açık bir oyun yok.</span>
            </li>
          )}
          {hidden
            .filter((game) => !playing || game.toLowerCase() !== playing.toLowerCase())
            .map((game) => (
              <li className="row offline" key={game}>
                <span className="dot" />
                <span className="row-name">{game}</span>
                <span className="row-note">gizli</span>
                <button className="row-btn" onClick={() => show(game)}>
                  göster
                </button>
              </li>
            ))}
        </ul>
      )}
    </Group>
  );
}
