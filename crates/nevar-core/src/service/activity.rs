//! "Playing now": telling the people we're connected to which game we're playing, and
//! remembering theirs. The game itself is found by [`crate::activity::Watcher`].

use iroh::EndpointId;

use super::{Service, control::Control, shown_playing};

/// Longer names are cut: a name is shown on one line.
const MAX_GAME_LEN: usize = 64;

impl Service {
    /// The game running here, from the activity watcher (or the bot); `None` when play stops.
    pub fn set_playing(&self, game: Option<String>) {
        let game = game.and_then(|g| clean_game(&g));
        let shown_before = self.shown_playing();
        *self.0.playing.lock().unwrap() = game;
        self.playing_changed(shown_before);
        self.changed();
    }

    /// What friends see of the game running here, given the settings.
    pub(super) fn shown_playing(&self) -> Option<String> {
        let game = self.0.playing.lock().unwrap().clone();
        shown_playing(&self.0.stored.lock().unwrap().settings, game.as_deref())
    }

    /// Tells everyone connected if what they see of our game changed from `before`.
    pub(super) fn playing_changed(&self, before: Option<String>) {
        let now = self.shown_playing();
        if now == before {
            return;
        }
        let ids: Vec<EndpointId> = self.0.peers.lock().unwrap().keys().copied().collect();
        for id in ids {
            self.send(&id, Control::Activity { game: now.clone() });
        }
    }

    pub(super) fn on_activity(&self, from: EndpointId, game: Option<String>) {
        let game = game.and_then(|g| clean_game(&g));
        if let Some(peer) = self.0.peers.lock().unwrap().get_mut(&from) {
            peer.playing = game;
        }
        self.changed();
    }
}

fn clean_game(name: &str) -> Option<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_GAME_LEN).collect();
    (!name.is_empty()).then_some(name)
}
