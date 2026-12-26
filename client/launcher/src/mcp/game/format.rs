//! Text returned by the game tools, including the legacy game_tool_call entry.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::fmt::Write;

pub(super) fn render(tool: &str, data: &Value) -> Result<String> {
    match tool {
        "player" => Ok(player(Player::deserialize(data)?)),
        "inventory" => inventory(Inventory::deserialize(data)?),
        "screen_read" | "screen_click" | "screen_click_at" | "screen_type" | "screen_key"
        | "screen_scroll" => screen(Screen::deserialize(data)?),
        "command" => Ok(command(Command::deserialize(data)?)),
        "mod_list" => Ok(Vec::<&str>::deserialize(data)?.join(" ")),
        "mod_info" => Ok(mod_info(ModInfo::deserialize(data)?)),
        "quest_chapter_list" => Ok(chapters(Vec::deserialize(data)?)),
        "quest_of_chapter" => Ok(quests(Vec::deserialize(data)?)),
        "block_find" => Ok(block_find(BlockFind::deserialize(data)?)),
        "block_fetch_box" => block_fetch_box(BlockBox::deserialize(data)?),
        // The host and the game already supply these texts, including partial failures and SNBT.
        "inventory_slot"
        | "block_harvest_result"
        | "block_place_box"
        | "block_place_discrete"
        | "block_break_box"
        | "block_break_discrete"
        | "block_use_item"
        | "container_slot_list"
        | "container_slot_move"
        | "container_drop_item"
        | "craft" => data
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("{tool}返回的结果不是文本")),
        _ => bail!("未知游戏文本工具 {tool}"),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    name: String,
    uuid: String,
    dim: String,
    pos: Position,
    health: f32,
    max_health: f32,
    food: i32,
    game_mode: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Position {
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    chunk_x: i32,
    chunk_z: i32,
    section_y: i32,
}

fn player(player: Player) -> String {
    let pos = player.pos;
    format!(
        "name {}\nuuid {}\ndim {}\npos {:?} {:?} {:?} yaw={:?} pitch={:?} chunk={},{} sectionY={}\nhealth {:?}/{:?}\nfood {}\ngameMode {}",
        player.name,
        player.uuid,
        player.dim,
        pos.x,
        pos.y,
        pos.z,
        pos.yaw,
        pos.pitch,
        pos.chunk_x,
        pos.chunk_z,
        pos.section_y,
        player.health,
        player.max_health,
        player.food,
        player.game_mode
    )
}

#[derive(Deserialize)]
struct Inventory {
    inv: Vec<Slot>,
    armor: Vec<Slot>,
    offhand: Vec<Slot>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Slot {
    id: i32,
    count: i32,
    item_id: String,
}

fn inventory(inventory: Inventory) -> Result<String> {
    let mut text = String::new();
    for (name, slots) in [
        ("inventory", inventory.inv),
        ("armor", inventory.armor),
        ("offhand", inventory.offhand),
    ] {
        if !text.is_empty() {
            text.push('\n');
        }
        writeln!(text, "{name}\nslotID count itemID")?;
        let mut empty = Vec::new();
        let header_end = text.len();
        for slot in slots {
            if slot.count == 0 && slot.item_id == "air" {
                empty.push(slot.id);
            } else {
                if text.len() > header_end {
                    text.push('\n');
                }
                write!(text, "{} {} {}", slot.id, slot.count, slot.item_id)?;
            }
        }
        if !empty.is_empty() {
            if text.len() > header_end {
                text.push('\n');
            }
            empty.sort_unstable();
            empty.dedup();
            text.push_str("empty");
            for range in empty.chunk_by(|a, b| a.checked_add(1) == Some(*b)) {
                let first = range[0];
                write!(text, " {first}")?;
                if range.len() > 1 {
                    write!(text, "..{}", range[range.len() - 1])?;
                }
            }
            text.push('\n');
        }
    }
    Ok(text)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Screen {
    version: i64,
    screen: Option<String>,
    title: String,
    gui_width: i32,
    gui_height: i32,
    gui_scale: f64,
    widgets: Vec<Widget>,
}

#[derive(Deserialize)]
struct Widget {
    id: i32,
    #[serde(rename = "type")]
    kind: String,
    text: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    active: bool,
    visible: bool,
    focused: bool,
    value: Option<String>,
}

fn screen(snapshot: Screen) -> Result<String> {
    let mut text = format!("version {}\n", snapshot.version);
    if let Some(class) = snapshot.screen {
        writeln!(text, "screen {class} \"{}\"", snapshot.title)?;
    } else {
        text.push_str(
            "no screen open (in world or loading); screen_key Escape opens the pause menu\n",
        );
    }
    write!(
        text,
        "gui {}x{} scale {:?}",
        snapshot.gui_width, snapshot.gui_height, snapshot.gui_scale
    )?;
    for widget in snapshot.widgets {
        write!(
            text,
            "\n#{} {} \"{}\" at {},{} {}x{}",
            widget.id, widget.kind, widget.text, widget.x, widget.y, widget.width, widget.height
        )?;
        if let Some(value) = widget.value {
            write!(text, " value=\"{value}\"")?;
        }
        if !widget.active {
            text.push_str(" inactive");
        }
        if !widget.visible {
            text.push_str(" hidden");
        }
        if widget.focused {
            text.push_str(" focused");
        }
    }
    Ok(text)
}

#[derive(Deserialize)]
struct Command {
    command: String,
    messages: Vec<String>,
}

fn command(result: Command) -> String {
    let mut text = format!("ran /{}\n", result.command);
    if result.messages.is_empty() {
        text.push_str(
            "no chat messages received; the command may have no output, or try a longer waitMs",
        );
    } else {
        text.push_str("chat messages received (may include unrelated chat):\n");
        text.push_str(&result.messages.join("\n"));
        text.truncate(text.trim_end().len());
    }
    text
}

#[derive(Deserialize)]
struct ModInfo {
    id: String,
    name: String,
    version: String,
    description: String,
    dependencies: Vec<ModDependency>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModDependency {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    ordering: String,
    side: String,
    version_range: String,
}

fn mod_info(info: ModInfo) -> String {
    let description = info
        .description
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ");
    let mut text = format!(
        "id {}\nname {}\nversion {}\ndescription {description}\ndependencies ",
        info.id, info.name, info.version
    );
    if info.dependencies.is_empty() {
        text.push_str("none");
    } else {
        let dependencies = info.dependencies.into_iter().map(|dep| {
            format!(
                "{}[type={},ordering={},side={},range={}]",
                dep.id, dep.kind, dep.ordering, dep.side, dep.version_range
            )
        });
        text.push_str(&dependencies.collect::<Vec<_>>().join("; "));
    }
    text
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chapter {
    id: String,
    title: String,
    group_id: String,
    group_title: String,
    completed: bool,
    quest_count: i32,
    completed_quest_count: i32,
}

fn chapters(chapters: Vec<Chapter>) -> String {
    chapters
        .into_iter()
        .map(|chapter| {
            format!(
                "{} title={} group={}:{} completed={} quests={} completedQuests={}",
                chapter.id,
                chapter.title,
                chapter.group_id,
                chapter.group_title,
                chapter.completed,
                chapter.quest_count,
                chapter.completed_quest_count
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Deserialize)]
struct Quest {
    id: String,
    title: String,
    state: QuestState,
    rules: QuestRules,
    dependencies: Vec<QuestDependency>,
    tasks: Vec<serde::de::IgnoredAny>,
    rewards: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct QuestState {
    completed: bool,
}

#[derive(Deserialize)]
struct QuestRules {
    optional: bool,
    repeatable: bool,
}

#[derive(Deserialize)]
struct QuestDependency {
    id: String,
}

fn quests(quests: Vec<Quest>) -> String {
    if quests.is_empty() {
        return "none".into();
    }
    quests.into_iter().map(|quest| {
        let dependencies = quest.dependencies.into_iter().map(|dep| dep.id).collect::<Vec<_>>();
        let deps = if dependencies.is_empty() { "none".into() } else { dependencies.join(",") };
        format!(
            "{} title={} completed={} optional={} repeatable={} tasks={} rewards={} deps={deps}",
            quest.id, quest.title, quest.state.completed, quest.rules.optional,
            quest.rules.repeatable, quest.tasks.len(), quest.rewards.len()
        )
    }).collect::<Vec<_>>().join("\n")
}

#[derive(Deserialize)]
struct BlockFind {
    groups: Vec<BlockGroup>,
}

#[derive(Deserialize)]
struct BlockGroup {
    id: String,
    count: i32,
    range: BlockRange,
}

#[derive(Deserialize)]
struct BlockRange {
    discrete: Vec<String>,
    #[serde(rename = "box")]
    boxes: Vec<BlockBounds>,
}

#[derive(Deserialize)]
struct BlockBounds {
    pos1: String,
    pos2: String,
}

fn block_find(result: BlockFind) -> String {
    result
        .groups
        .into_iter()
        .map(|group| {
            let mut parts = Vec::new();
            if !group.range.discrete.is_empty() {
                parts.push(format!("discrete\n{}", group.range.discrete.join(" , ")));
            }
            if !group.range.boxes.is_empty() {
                let boxes = group
                    .range
                    .boxes
                    .into_iter()
                    .map(|bounds| format!("{} ~ {}", bounds.pos1, bounds.pos2))
                    .collect::<Vec<_>>();
                parts.push(format!("box\n{}", boxes.join(" , ")));
            }
            format!("{}x {}\n{}", group.count, group.id, parts.join("\n\n"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlockBox {
    from: String,
    to: String,
    size_x: i32,
    size_y: i32,
    size_z: i32,
    total: i32,
    palette: Vec<String>,
    layers: Vec<Layer>,
}

#[derive(Deserialize)]
struct Layer {
    y: i32,
    rows: Vec<String>,
}

fn block_fetch_box(result: BlockBox) -> Result<String> {
    let mut text = format!(
        "from {} to {} size {}x{}x{} total {}\norder layer=y row=z col=x\npalette\n",
        result.from, result.to, result.size_x, result.size_y, result.size_z, result.total
    );
    for (index, id) in result.palette.iter().enumerate() {
        writeln!(text, "{index} {id}")?;
    }
    for layer in result.layers {
        write!(text, "\ny={}\n{}", layer.y, layer.rows.join("\n"))?;
    }
    text.truncate(text.trim_end().len());
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_legacy_game_text() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../../common/game-api/vectors/render.json"
        ))
        .unwrap();
        for case in cases {
            let tool = case["tool"].as_str().unwrap();
            let text = render(tool, &case["data"]).unwrap();
            assert_eq!(text, case["text"].as_str().unwrap(), "{tool}");
        }
    }

    #[test]
    fn preserves_host_text_and_slot_details() {
        let text = "  {\"count\":1,\"failures\":{}}\n";
        for tool in [
            "block_harvest_result",
            "block_place_box",
            "block_place_discrete",
            "block_break_box",
            "block_break_discrete",
            "block_use_item",
            "container_slot_list",
            "container_slot_move",
            "container_drop_item",
            "craft",
        ] {
            assert_eq!(render(tool, &json!(text)).unwrap(), text, "{tool}");
            assert!(render(tool, &json!({})).is_err(), "{tool}");
        }
        let detail = "1 minecraft:stick\n{id:\"minecraft:stick\",count:1}";
        assert_eq!(render("inventory_slot", &json!(detail)).unwrap(), detail);
    }

    #[test]
    fn every_screen_operation_returns_the_same_snapshot_format() {
        let snapshot = json!({
            "version": 1, "screen": null, "title": "", "guiWidth": 320, "guiHeight": 180,
            "guiScale": 3.0, "widgets": []
        });
        let expected = render("screen_read", &snapshot).unwrap();
        for tool in [
            "screen_click",
            "screen_click_at",
            "screen_type",
            "screen_key",
            "screen_scroll",
        ] {
            assert_eq!(render(tool, &snapshot).unwrap(), expected, "{tool}");
        }
    }

    #[test]
    fn rejects_malformed_snapshots() {
        assert!(render("screen_read", &json!({"version": 1})).is_err());
        assert!(render("inventory", &json!({"inv": []})).is_err());
        assert!(render("mod_list", &json!(["minecraft", 4])).is_err());
        assert!(render("command", &json!({"command": "say hi", "messages": null})).is_err());
    }
}
