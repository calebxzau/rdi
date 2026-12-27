use crate::{
    api::dm::State,
    play::room::{Brief, supported},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub join: bool,
    pub host: bool,
    pub takeover: bool,
    pub layout: Option<&'static str>,
}

impl Capabilities {
    pub fn requires_launcher(self) -> bool {
        self.layout == Some("1.20.1")
    }

    pub fn can_play(self, state: State) -> bool {
        match state {
            State::Offline => self.takeover,
            // The game can wait for the host while it is saving or its status is unknown.
            State::Online | State::Leaving | State::Unavailable => self.join,
        }
    }
}

pub(crate) fn for_game(mc: &str, loader: &str, with_core: bool) -> Capabilities {
    if !with_core {
        return Capabilities::default();
    }
    let layout = match (mc, loader.to_ascii_lowercase().as_str()) {
        ("1.20.1", "forge" | "fabric") => "1.20.1",
        ("1.21.1", "neoforge") => "1.21.1",
        _ => return Capabilities::default(),
    };
    Capabilities {
        join: true,
        host: true,
        takeover: true,
        layout: Some(layout),
    }
}

/// RDI pack launches install Core before starting the game.
pub(crate) fn for_pack(pack: &Brief) -> Capabilities {
    supported(pack).map_or_else(Capabilities::default, |(mc, loader)| {
        for_game(mc, loader, true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_needs_the_supported_runtime_and_core() {
        let supported = for_game("1.21.1", "NeoForge", true);
        assert!(supported.join && supported.host && supported.takeover);
        assert_eq!(supported.layout, Some("1.21.1"));
        assert!(!supported.requires_launcher());
        for loader in ["Forge", "forge", "Fabric", "fabric"] {
            let supported = for_game("1.20.1", loader, true);
            assert!(supported.join && supported.host && supported.takeover);
            assert_eq!(supported.layout, Some("1.20.1"));
            assert!(supported.requires_launcher());
            assert_eq!(for_game("1.20.1", loader, false), Capabilities::default());
        }
        for (mc, loader, core) in [
            ("1.21.1", "NeoForge", false),
            ("1.21.1", "Fabric", true),
            ("1.20.1", "NeoForge", true),
            ("1.21.1", "Forge", true),
            ("1.7.10", "forge", true),
            ("26.1", "NeoForge", true),
        ] {
            assert_eq!(for_game(mc, loader, core), Capabilities::default());
        }
    }

    #[test]
    fn waiting_to_join_and_taking_over_are_distinct() {
        let join_only = Capabilities {
            join: true,
            ..Default::default()
        };
        let full = for_game("1.21.1", "neoforge", true);
        for state in [
            State::Online,
            State::Offline,
            State::Leaving,
            State::Unavailable,
        ] {
            assert!(!Capabilities::default().can_play(state));
            assert!(full.can_play(state));
            assert_eq!(join_only.can_play(state), state != State::Offline);
        }
    }
}
