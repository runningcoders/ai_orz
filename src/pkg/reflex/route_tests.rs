use super::{ReflexRoute, SOURCE_AGENT, SOURCE_GAME, SOURCE_SYSTEM, SOURCE_USER, route_signal};
use crate::pkg::reflex::SensorSignal;

#[test]
fn guidance_sources_route_to_brain() {
    for source in [SOURCE_USER, SOURCE_AGENT, SOURCE_SYSTEM] {
        let signal = SensorSignal::new(source, "guidance", serde_json::json!({"text": "玩原神"}));
        assert_eq!(
            route_signal(&signal),
            ReflexRoute::Brain,
            "{source} 应走旁路大脑"
        );
    }
}

#[test]
fn game_and_unknown_sources_route_to_ruleset() {
    for source in [SOURCE_GAME, "screen", "keyboard", "new_device"] {
        let signal = SensorSignal::new(source, "frame", serde_json::json!({}));
        assert_eq!(
            route_signal(&signal),
            ReflexRoute::Ruleset,
            "{source} 应走规则集"
        );
    }
}

#[test]
fn route_strings_are_stable_for_output_events() {
    assert_eq!(ReflexRoute::Brain.as_str(), "brain");
    assert_eq!(ReflexRoute::Ruleset.as_str(), "ruleset");
}
