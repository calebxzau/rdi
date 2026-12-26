//! An opt-in probe for an isolated, offline NeoForge development run.
//! RDI_GAME_PROBE points to a private game directory with a trusted command.json
//! (argv including java.exe, no IPC properties) that opens a disposable world.
use super::*;
use crate::mcp::tools;
use serde_json::json;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires an offline NeoForge game fixture and desktop"]
async fn managed_game_api_probe() -> anyhow::Result<()> {
    let dir = std::path::PathBuf::from(std::env::var("RDI_GAME_PROBE")?);
    let command: Vec<String> = serde_json::from_slice(&std::fs::read(dir.join("command.json"))?)?;
    let (context, _ui) = crate::mcp::tests::context_with_ui();
    let sessions = &context.sessions;
    sessions.set_journal(dir.join("running_games.json"));
    let id = sessions.admit_room("probe", "game-probe", false)?.unwrap();
    let mut argv = vec![command[0].clone()];
    sessions.ipc_args(&id, &mut argv).await?;
    argv.extend_from_slice(&command[1..]);
    sessions.expect_game_tools(&id);
    spawn_and_watch(
        sessions,
        &id,
        &argv,
        &dir,
        "game-probe",
        None,
        Some(("1.21.1", "neoforge")),
    )?;
    let result = async {
        let start = Instant::now();
        loop {
            if dir.join("saved-marker").exists() && sessions.connection(&id).is_ok_and(|link| {
                link.events()
                    .borrow()
                    .state
                    .as_ref()
                    .is_some_and(|s| s["state"] == "singleplayer")
            }) {
                break;
            }
            anyhow::ensure!(
                sessions.session_alive(&id) && start.elapsed() < Duration::from_secs(180),
                "World failed to open"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let count = tools::list(&context)["tools"].as_array().unwrap().len();
        println!(
            "World ready in {:?}, {count} launcher tools",
            start.elapsed()
        );
        anyhow::ensure!(
            !dir.join("standard_mcp_port.txt").exists(),
            "unexpected legacy game listener"
        );
        let mut failures = vec![];
        for (name, args) in [
            ("game_player_get", json!({})),
            ("game_inventory_query", json!({"action":"list"})),
            ("game_inventory_query", json!({"action":"slot","slotId":3})),
            ("game_screen_get", json!({})),
            ("game_screenshot_get", json!({"scale":0.5})),
            ("game_mod_query", json!({"action":"list"})),
            ("game_mod_query", json!({"action":"get","id":"rdi"})),
            (
                "game_command_execute",
                json!({"command":"time query daytime","waitMs":500}),
            ),
            ("game_resource_resolve", json!({"text":"diamond"})),
            ("game_resource_resolve", json!({"text":"gold_block"})),
            ("game_block_query", json!({"action":"fetch_box","from":"0 -60 0","to":"0 -60 0"})),
            (
                "game_recipe_query",
                json!({"action":"list","items":["minecraft:stick"]}),
            ),
            (
                "game_recipe_query",
                json!({"action":"tree","outputItemId":"minecraft:stick","maxDepth":2}),
            ),
            ("game_tool_call", json!({"tool":"inventory"})),
        ] {
            let at = Instant::now();
            let reply = tools::call(&context, name, &args)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            let first = &reply["content"][0];
            let text = first["text"].as_str().unwrap_or("");
            println!(
                "{name} {args} {:?} {} bytes {}",
                at.elapsed(),
                reply.to_string().len(),
                text.chars().take(180).collect::<String>()
            );
            let expected = match name {
                "game_inventory_query" | "game_tool_call" => text.contains("diamond") && text.contains("37"),
                "game_block_query" => text.contains("gold_block"),
                "game_resource_resolve" => text.contains(args["text"].as_str().unwrap()),
                "game_screen_get" => text.starts_with("version "),
                "game_screenshot_get" => first["type"] == "image" && first["data"].as_str().is_some_and(|s| s.starts_with("iVBOR") && s.len() > 1024),
                "game_recipe_query" => text.contains("stick"),
                "game_player_get" => text.contains("LocalProbe"),
                _ => !text.is_empty(),
            };
            if reply["isError"] != false || !expected {
                failures.push(name);
            }
        }
        anyhow::ensure!(failures.is_empty(), "Game API probes failed: {failures:?}");
        Ok(())
    }
    .await;
    sessions.begin_close();
    if result.is_err() {
        for line in sessions.lines(&id).iter().rev().take(24).rev() {
            eprintln!("{line}");
        }
    }
    tokio::time::timeout(Duration::from_secs(60), async {
        while sessions.awaiting_games() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await?;
    result
}
