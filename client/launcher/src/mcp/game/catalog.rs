//! The game advertises operation IDs only. All public names, schemas and
//! side-effect annotations come from the launcher's compiled-in allowlist.
use super::super::dispatch::{self, InternalOp, ResolvedCall};
use crate::{game, ipc::Session, play::Sessions};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Deserialize)]
pub(super) struct Route {
    pub tool: &'static str,
    pub method: &'static str,
    entry: &'static str,
    action: Option<&'static str>,
}

static ROUTES: LazyLock<Vec<Route>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../../common/game-api/methods.json"))
        .expect("game API mapping")
});

static SCHEMAS: LazyLock<BTreeMap<String, Value>> = LazyLock::new(|| {
    let list: Vec<Value> =
        serde_json::from_str(include_str!("../../../../../common/game-api/tools.json"))
            .expect("game tool definitions");
    let mut schemas: BTreeMap<_, _> = list
        .into_iter()
        .map(|t| (t["name"].as_str().unwrap().to_owned(), t))
        .collect();
    schemas.get_mut("screenshot").unwrap()["inputSchema"]["properties"]["scale"] = json!({"type":"number","minimum":0.1,"maximum":1,"description":"Resize the returned PNG in the launcher. Default 1."});
    schemas
});

impl Route {
    fn schema(&self) -> &'static Value {
        &SCHEMAS[self.tool]["inputSchema"]
    }

    pub fn read_only(&self) -> bool {
        SCHEMAS[self.tool]["annotations"]["readOnlyHint"] == true
    }

    pub fn validate(&self, args: &Value) -> Result<()> {
        dispatch::validate(args, self.schema(), self.tool)?;
        match self.tool {
            "screenshot" => {
                if let Some(scale) = args.get("scale") {
                    ensure!(
                        scale.as_f64().is_some_and(|s| (0.1..=1.0).contains(&s)),
                        "scale must be 0.1 to 1"
                    );
                }
            }
            "command" => {
                let cmd = args["command"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches('/')
                    .trim();
                ensure!(
                    !cmd.is_empty()
                        && cmd.encode_utf16().count() <= 255
                        && !cmd.contains(['\n', '\r']),
                    "Invalid game command"
                );
                let mut words = cmd.split_whitespace();
                let root = words.next().unwrap();
                let create = root
                    .rsplit(':')
                    .next()
                    .is_some_and(|v| v.eq_ignore_ascii_case("rdi"))
                    && words.next().is_some_and(|s| s.eq_ignore_ascii_case("host"))
                    && words
                        .next()
                        .is_some_and(|s| s.eq_ignore_ascii_case("create"));
                ensure!(!create, "Only the player may create a DM host in game.");
            }
            "mod_info" => {
                let id = args["id"].as_str().unwrap_or("").trim();
                ensure!(
                    !id.is_empty()
                        && id.bytes().all(|c| c.is_ascii_lowercase()
                            || c.is_ascii_digit()
                            || b"_.-".contains(&c)),
                    "Invalid mod id"
                );
            }
            "quest_of_chapter" => ensure!(
                args["id"].as_str().is_some_and(|s| !s.trim().is_empty()),
                "Empty chapter id"
            ),
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn find(tool: &str) -> Result<&'static Route> {
    ROUTES
        .iter()
        .find(|r| r.tool == tool)
        .with_context(|| format!("Unknown game tool: {tool}"))
}

pub(super) fn supported(link: &Session) -> Vec<&'static Value> {
    ROUTES
        .iter()
        .filter(|r| game::supports(link, r.method))
        .map(|r| &SCHEMAS[r.tool])
        .collect()
}

/// Multi-game discovery is the union. Execution always rechecks one selected session.
pub(crate) fn extend(sessions: &Sessions, list: &mut Value) {
    let links: Vec<_> = sessions
        .views()
        .into_iter()
        .filter(|s| s.ai == crate::play::GameAi::Ready)
        .filter_map(|s| sessions.connection(&s.id).ok())
        .collect();
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for route in ROUTES
        .iter()
        .filter(|r| links.iter().any(|link| game::supports(link, r.method)))
    {
        groups.entry(route.entry).or_default().push(route);
    }
    for (name, routes) in groups {
        list["tools"]
            .as_array_mut()
            .unwrap()
            .push(definition(name, &routes));
    }
}

fn definition(name: &str, routes: &[&Route]) -> Value {
    let read = routes.iter().all(|r| r.read_only());
    let first = routes[0];
    let mut schema = first.schema().clone();
    let description = if first.action.is_some() {
        let mut actions = Vec::new();
        schema = json!({"type":"object","properties":{},"required":["action"],"additionalProperties":false});
        for r in routes {
            actions.push(r.action.unwrap());
            for (key, rule) in r.schema()["properties"].as_object().unwrap() {
                // Shared fields are validated against the selected action at call time.
                let public = &mut schema["properties"][key];
                if public.is_null() {
                    *public = rule.clone();
                } else if public != rule {
                    *public = json!({"type":rule["type"]});
                }
            }
        }
        let hint = format!(
            "{} · {}. Use action=help with topic for arguments.",
            name.trim_start_matches("game_").replace('_', " "),
            actions.join(", ")
        );
        actions.push("help");
        schema["properties"]["action"] = json!({"type":"string","enum":actions});
        schema["properties"]["topic"] = json!({"type":"string"});
        hint
    } else {
        SCHEMAS[first.tool]["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    schema["properties"]["session"] = json!({"type":"string","description":"Game session from launcher_status_get. Required with multiple games."});
    let guidance = match name {
        "game_screen_control" => {
            " Read game_screen_get first and use its current version and widget IDs."
        }
        "game_block_edit" => {
            " Find blocks via game_block_query. Before breaking for drops, check harvest_result with the intended slot. Preview with test=true when supported."
        }
        "game_craft_execute" | "game_container_manage" => " Preview with test=true when supported.",
        "game_command_execute" => " Never enter /rdi host create for the player.",
        _ => "",
    };
    let warning = if read {
        ""
    } else {
        " Confirm changes with the player. Never retry an uncertain result."
    };
    json!({"name": name, "annotations":{"readOnlyHint":read,"destructiveHint":!read},
        "description":format!("{description}{guidance}{warning}"), "inputSchema":schema})
}

/// Translate grouped names into the same validated request used by game_tool_call.
pub(crate) fn resolve(name: &str, args: &Value) -> Option<Result<ResolvedCall>> {
    let first = ROUTES.iter().find(|r| r.entry == name)?;
    Some((|| {
        let mut inner = args
            .as_object()
            .context("arguments must be an object")?
            .clone();
        let session = inner.remove("session");
        let route = if first.action.is_some() {
            let action = inner.remove("action").context("Missing action")?;
            let candidates = || ROUTES.iter().filter(|r| r.entry == name);
            if action == "help" {
                let topic = inner.remove("topic");
                ensure!(inner.is_empty(), "Expected only action and topic for help");
                let mut help = Vec::new();
                for r in
                    candidates().filter(|r| topic.as_ref().is_none_or(|t| t == r.action.unwrap()))
                {
                    let mut doc = format!(
                        "{name} action={}\n{}",
                        r.action.unwrap(),
                        SCHEMAS[r.tool]["description"].as_str().unwrap()
                    );
                    super::super::render::describe_arguments(&mut doc, r.schema());
                    help.push(doc);
                }
                ensure!(!help.is_empty(), "Unknown game action. Try action=help.");
                return Ok(ResolvedCall::Help(help.join("\n")));
            }
            candidates()
                .find(|r| action == r.action.unwrap())
                .context("Unknown game action. Try action=help.")?
        } else {
            first
        };
        let mut args = json!({"tool":route.tool,"arguments":inner});
        if let Some(id) = session {
            ensure!(
                id.as_str().is_some_and(|v| !v.trim().is_empty()),
                "Invalid game session"
            );
            args["session"] = id;
        }
        Ok(ResolvedCall::Run(InternalOp::GameToolCall, args))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn all_public_routes_preserve_the_original_arguments_and_effects() {
        let samples: BTreeMap<String, Value> = serde_json::from_str(include_str!(
            "../../../../../common/game-api/vectors/arguments.json"
        ))
        .unwrap();
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        assert_eq!(ROUTES.len(), 30);
        assert_eq!(ROUTES.iter().filter(|r| r.read_only()).count(), 16);
        assert_eq!(
            ROUTES
                .iter()
                .map(|r| r.method)
                .collect::<BTreeSet<_>>()
                .len(),
            29
        );
        assert_eq!(
            ROUTES.iter().map(|r| r.tool).collect::<BTreeSet<_>>(),
            SCHEMAS.keys().map(String::as_str).collect()
        );
        assert_eq!(samples.len(), ROUTES.len());
        for r in ROUTES.iter() {
            groups.entry(r.entry).or_default().push(r);
        }
        assert_eq!(groups.len(), 15);
        for (entry, routes) in groups {
            let tool = definition(entry, &routes);
            for r in routes {
                assert_eq!(
                    tool["annotations"]["readOnlyHint"],
                    r.read_only(),
                    "{entry}"
                );
                let original = &samples[r.tool];
                r.validate(original).unwrap();
                let mut args = original.clone();
                args["session"] = json!("one");
                if let Some(action) = r.action {
                    args["action"] = json!(action);
                }
                dispatch::validate(&args, &tool["inputSchema"], entry).unwrap();
                let ResolvedCall::Run(InternalOp::GameToolCall, normalized) =
                    resolve(entry, &args).unwrap().unwrap()
                else {
                    panic!("{entry}")
                };
                assert_eq!(
                    normalized,
                    json!({"session":"one","tool":r.tool,"arguments":original})
                );
                let mut invalid = original.clone();
                invalid["unknownParameter"] = json!(true);
                assert!(r.validate(&invalid).is_err(), "{}", r.tool);
            }
        }
    }

    #[test]
    fn invalid_nested_and_protected_actions_never_reach_the_game() {
        for command in [
            "//rdi HOST create",
            "ThisMod:rdi  host  CREATE test",
            "/time\n/rdi host create",
            "  /  ",
        ] {
            assert!(
                find("command")
                    .unwrap()
                    .validate(&json!({"command":command}))
                    .is_err()
            );
        }
        for (name, args) in [
            (
                "container_slot_move",
                json!({"groups":[{"from":{},"to":{},"moves":[{"fromSlotId":0,"count":0}]}]}),
            ),
            (
                "block_place_discrete",
                json!({"blockId":"stone","targets":[{"pos":"0 1 1","state":{"bad":1}}]}),
            ),
            ("screen_click", json!({"version":17,"widget":0,"button":3})),
            ("screenshot", json!({"scale":0.001})),
        ] {
            assert!(find(name).unwrap().validate(&args).is_err(), "{name}");
        }
    }
}
