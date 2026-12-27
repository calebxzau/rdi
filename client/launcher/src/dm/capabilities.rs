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
    pub fn can_play(self, state: State) -> bool {
        match state {
            State::Offline => self.takeover,
            // The game can wait for the host while it is saving or its status is unknown.
            State::Online | State::Leaving | State::Unavailable => self.join,
        }
    }
}

pub(crate) fn for_game(mc: &str, loader: &str, with_core: bool) -> Capabilities {
    // The isolated live harness exercises new Core builds before a loader is
    // offered to players. Never infer support from arbitrary installed mods.
    #[cfg(test)]
    if mc == "1.20.1"
        && with_core
        && ["forge", "fabric"]
            .iter()
            .any(|id| loader.eq_ignore_ascii_case(id))
        && std::env::var_os("RDI_DM_LIVE_DIR").is_some()
        && std::env::var("RDI_DM_LIVE_DEFAULT").as_deref() == Ok("1")
    {
        return Capabilities {
            join: true,
            host: true,
            takeover: true,
            layout: Some("1.20.1"),
        };
    }
    if with_core && mc == "1.21.1" && loader.eq_ignore_ascii_case("neoforge") {
        Capabilities {
            join: true,
            host: true,
            takeover: true,
            layout: Some("1.21.1"),
        }
    } else {
        Capabilities::default()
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
        for (mc, loader, core) in [
            ("1.21.1", "NeoForge", false),
            ("1.21.1", "Fabric", true),
            ("1.20.1", "Forge", true),
            ("1.20.1", "Fabric", true),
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
