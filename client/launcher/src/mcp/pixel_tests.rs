use std::{fs, path::PathBuf, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    pixel::Store,
    tests::{Live, context_with_ui, runtime},
    tools,
};
use crate::test_dir::TestDir;

const PROJECT: &str = "pixel_project_manage";
const EDIT: &str = "pixel_canvas_edit";
const INSPECT: &str = "pixel_image_inspect";

fn live(root: PathBuf) -> Live {
    let (mut context, _) = context_with_ui();
    context.pixel = Arc::new(Store::new(root));
    Live::with_context(context)
}

fn canvas_id(text: &str) -> Uuid {
    let id = text
        .split_whitespace()
        .next()
        .unwrap()
        .strip_prefix("canvas_id=")
        .unwrap();
    let id = Uuid::parse_str(id).unwrap();
    assert_eq!(id.get_version_num(), 7);
    id
}

fn create(live: &Live) -> Uuid {
    let text = live.wire(
        PROJECT,
        json!({"action":"create","width":3,"height":2,"kind":"item"}),
        false,
    );
    assert!(
        text.contains("revision=0") && text.contains("size=3x2"),
        "{text}"
    );
    canvas_id(&text)
}

fn wire_result(live: &Live, name: &str, args: Value) -> Value {
    let reply = live.rpc(json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":name,"arguments":args}
    }));
    let result = &reply["result"];
    assert_eq!(result["isError"], false, "{reply}");
    assert!(result.get("structuredContent").is_none(), "{reply}");
    result.clone()
}

fn inspect_text(live: &Live, args: Value, id: Uuid, revision: u64) -> Value {
    let result = wire_result(live, INSPECT, args);
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text = content[0]["text"].as_str().unwrap();
    let (header, data) = text.split_once('\n').unwrap();
    assert_eq!(header, format!("canvas_id={id} revision={revision}"));
    serde_json::from_str(data).unwrap()
}

#[test]
fn item_and_block_quality_selects_native_texture_size_and_defaults_to_high() {
    let dir = TestDir::new("rdipx-quality");
    let live = live(dir.join("exports"));
    let list = live.rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
    let project = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == PROJECT)
        .unwrap();
    assert_eq!(
        project["inputSchema"]["properties"]["quality"]["enum"],
        json!(["low", "medium", "high"])
    );
    let help = live.wire(PROJECT, json!({"action":"help"}), false);
    assert!(help.contains("64x64, default"), "{help}");
    for kind in ["item", "block"] {
        for (quality, side) in [
            (None, 64u32),
            (Some("low"), 16),
            (Some("medium"), 32),
            (Some("high"), 64),
        ] {
            let mut args = json!({"action":"create","kind":kind});
            if let Some(quality) = quality {
                args["quality"] = json!(quality);
            }
            let created = live.wire(PROJECT, args, false);
            assert!(
                created.contains(&format!("size={side}x{side}")),
                "{created}"
            );
            let id = canvas_id(&created);
            let last = side - 1;
            live.wire(
                EDIT,
                json!({"canvas_id":id,"revision":0,"ops":[{"op":"set","points":[[last,last,"#3399FF"]]}]}),
                false,
            );
            let export = live.wire(
                PROJECT,
                json!({"action":"export","canvas_id":id,"revision":1}),
                false,
            );
            let png = image::open(export_path(&export)).unwrap().to_rgba8();
            assert_eq!(png.dimensions(), (side, side));
            assert_eq!(png.get_pixel(last, last).0, [51, 153, 255, 255]);
        }
    }
}

#[test]
fn quality_preserves_explicit_sizes_and_rejects_conflicting_requests() {
    let dir = TestDir::new("rdipx-quality-validation");
    let live = live(dir.join("exports"));
    for args in [
        json!({"action":"create","kind":"item","width":32}),
        json!({"action":"create","kind":"block","height":32,"quality":"medium"}),
        json!({"action":"create","kind":"block","quality":"low","width":16,"height":32}),
        json!({"action":"create","kind":"item","quality":"ultra"}),
        json!({"action":"create","kind":"item","quality":null}),
        json!({"action":"create","kind":"ui_atlas"}),
        json!({"action":"create","kind":"generic"}),
        json!({"action":"create","kind":"ui_atlas","width":64,"height":64,"quality":"high"}),
        json!({"action":"create","kind":"generic","quality":"low"}),
    ] {
        live.wire(PROJECT, args, true);
    }
    assert_eq!(
        live.wire(PROJECT, json!({"action":"list"}), false),
        "No active canvases."
    );
    let created = live.wire(
        PROJECT,
        json!({"action":"create","kind":"block","quality":"medium","width":32,"height":32}),
        false,
    );
    assert!(created.contains("size=32x32"), "{created}");
    let id = canvas_id(&created);
    live.wire(
        PROJECT,
        json!({"action":"save","canvas_id":id,"revision":0,"path":"ore.rdipx"}),
        false,
    );
    live.wire(PROJECT, json!({"action":"close","canvas_id":id}), false);
    let reopened = live.wire(PROJECT, json!({"action":"open","path":"ore.rdipx"}), false);
    assert!(reopened.contains("size=32x32"), "{reopened}");
    for kind in ["item", "block", "ui_atlas", "generic"] {
        let custom = live.wire(
            PROJECT,
            json!({"action":"create","kind":kind,"width":48,"height":24}),
            false,
        );
        assert!(custom.contains("size=48x24"), "{custom}");
    }
}

#[test]
fn offline_canvas_lifecycle_inspection_and_export() {
    let dir = TestDir::new("rdi-pixel-mcp");
    let root = dir.join("exports");
    let live = live(root.clone());
    let list = live.rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
    let tools = list["result"]["tools"].as_array().unwrap();
    for name in [PROJECT, EDIT, INSPECT] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    let help = live.wire(PROJECT, json!({"action":"help"}), false);
    assert!(
        help.contains("skip_transparent") && help.contains("#RRGGBB/AA"),
        "{help}"
    );
    let id = create(&live);
    let source = format!("canvas:{id}");
    let meta = inspect_text(&live, json!({"source":source}), id, 0);
    assert_eq!(meta["bbox"], Value::Null);
    assert_eq!(meta["nontransparent_pixels"], 0);
    let edit = live.wire(
        EDIT,
        json!({
            "canvas_id":id,"revision":0,"palette":{"a":"#FF0000","b":"#123456/80"},
            "ops":[{"op":"grid","x":0,"y":0,"rows":["a.b","..a"]}]
        }),
        false,
    );
    assert!(
        edit.contains("revision=1 changed_pixels=3 changed_bbox=[0,0,3,2]"),
        "{edit}"
    );

    let meta = inspect_text(&live, json!({"source":source,"region":[1,0,2,2]}), id, 1);
    assert_eq!(meta["bbox"], json!([2, 0, 1, 2]));
    assert_eq!(meta["nontransparent_pixels"], 2);
    let grid = inspect_text(&live, json!({"source":source,"mode":"grid"}), id, 1);
    let first = grid["rows"][0].as_str().unwrap().as_bytes();
    let second = grid["rows"][1].as_str().unwrap().as_bytes();
    assert_eq!(first[0], second[2]);
    assert_eq!(first[1], b'.');
    assert_ne!(first[2], b'.');
    assert_ne!(first[0], first[2]);
    let sample = inspect_text(
        &live,
        json!({"source":source,"mode":"sample","points":[[2,0],[1,1]]}),
        id,
        1,
    );
    assert_eq!(
        sample["points"],
        json!([
            {"x":2,"y":0,"color":"#123456/80"}, {"x":1,"y":1,"color":"transparent"}
        ])
    );

    for mode in ["visual", "tile_3x3"] {
        let result = wire_result(
            &live,
            INSPECT,
            json!({"source":source,"mode":mode,"show_grid":true}),
        );
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert!(
            content[0]["text"]
                .as_str()
                .unwrap()
                .contains(&format!("canvas_id={id} revision=1 mode={mode}"))
        );
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/png");
        let bytes = STANDARD
            .decode(content[1]["data"].as_str().unwrap())
            .unwrap();
        let png = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).unwrap();
        assert_eq!(png.color(), image::ColorType::Rgba8);
        assert!((3..=1024).contains(&png.width()) && (2..=1024).contains(&png.height()));
    }

    assert!(!root.exists());
    let export = || {
        let text = live.wire(
            PROJECT,
            json!({"action":"export","canvas_id":id,"revision":1}),
            false,
        );
        let path = PathBuf::from(text.split_once("\npath=").unwrap().1);
        assert_eq!(path.parent(), Some(root.as_path()));
        assert_eq!(path.extension().unwrap(), "png");
        path
    };
    let first = export();
    let second = export();
    assert_ne!(first, second);
    assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
    let png = image::open(first).unwrap();
    assert_eq!(
        (png.width(), png.height(), png.color()),
        (3, 2, image::ColorType::Rgba8)
    );
    assert_eq!(
        png.into_rgba8().into_raw(),
        [
            255, 0, 0, 255, 0, 0, 0, 0, 0x12, 0x34, 0x56, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0,
            255,
        ]
    );

    let native = inspect_png(&live, json!({"source":source,"mode":"native"}));
    assert_eq!(native, image::open(&second).unwrap().to_rgba8());
    let crop = inspect_png(
        &live,
        json!({"source":source,"mode":"native","region":[1,0,2,1]}),
    );
    assert_eq!(crop.into_raw(), [0, 0, 0, 0, 0x12, 0x34, 0x56, 0x80]);

    let projects = live.wire(PROJECT, json!({"action":"list"}), false);
    assert!(
        projects.contains(&format!("canvas_id={id} revision=1")),
        "{projects}"
    );
    let close = live.wire(PROJECT, json!({"action":"close","canvas_id":id}), false);
    assert!(close.contains("revision=1 closed"), "{close}");
    assert!(
        live.wire(INSPECT, json!({"source":source}), true)
            .contains("Unknown canvas")
    );
    assert_eq!(
        live.wire(PROJECT, json!({"action":"list"}), false),
        "No active canvases."
    );
    assert!(second.is_file());
}

#[test]
fn invalid_operations_leave_revision_palette_pixels_and_disk_intact() {
    let dir = TestDir::new("rdi-pixel-invalid");
    let root = dir.join("exports");
    let live = live(root.clone());
    let id = create(&live);
    let source = format!("canvas:{id}");
    let error = live.wire(
        EDIT,
        json!({
            "canvas_id":id,"revision":0,"palette":{"a":"#FF0000"},"ops":[
                {"op":"set","points":[[0,0,"a"]]}, {"op":"set","points":[[3,0,"a"]]}
            ]
        }),
        true,
    );
    assert!(error.contains("ops[1]"), "{error}");
    live.wire(
        EDIT,
        json!({
            "canvas_id":id,"revision":0,"ops":[{"op":"set","points":[[0,0,"a"]]}]
        }),
        true,
    );
    let meta = inspect_text(&live, json!({"source":source}), id, 0);
    assert_eq!(meta["nontransparent_pixels"], 0);

    for (name, args) in [
        (
            PROJECT,
            json!({"action":"create","width":513,"height":1,"kind":"block"}),
        ),
        (PROJECT, json!({"action":"list","canvas_id":id})),
        (
            PROJECT,
            json!({"action":"export","canvas_id":id,"revision":1}),
        ),
        (
            PROJECT,
            json!({"action":"export","canvas_id":id,"revision":0,"path":dir.join("escape.png")}),
        ),
        (PROJECT, json!({"action":"close","canvas_id":"../outside"})),
        (
            EDIT,
            json!({"canvas_id":id,"revision":0,"ops":[{"op":"clear","typo":true}]}),
        ),
        (
            EDIT,
            json!({"canvas_id":id,"revision":null,"ops":[{"op":"clear"}]}),
        ),
        (INSPECT, json!({"source":"file:../outside.png"})),
        (INSPECT, json!({"source":source,"mode":"sample"})),
        (
            INSPECT,
            json!({"source":source,"mode":"sample","points":[[3,0]]}),
        ),
        (
            INSPECT,
            json!({"source":source,"mode":"grid","region":[0,0,2,3]}),
        ),
        (INSPECT, json!({"source":source,"show_grid":false})),
    ] {
        live.wire(name, args, true);
    }
    inspect_text(&live, json!({"source":source}), id, 0);
    assert_eq!(dir.read_dir().unwrap().count(), 0);
}

#[test]
fn concurrent_edits_require_the_current_revision() {
    let (context, _) = context_with_ui();
    runtime().block_on(async {
        let created = tools::call(
            &context,
            PROJECT,
            &json!({"action":"create","width":1,"height":1,"kind":"generic"}),
        )
        .await
        .unwrap();
        let id = canvas_id(created["content"][0]["text"].as_str().unwrap());
        let a =
            json!({"canvas_id":id,"revision":0,"ops":[{"op":"set","points":[[0,0,"#123456"]]}]});
        let b =
            json!({"canvas_id":id,"revision":0,"ops":[{"op":"set","points":[[0,0,"#765432"]]}]});
        let (a, b) = tokio::join!(
            tools::call(&context, EDIT, &a),
            tools::call(&context, EDIT, &b)
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_ne!(a["isError"], b["isError"], "{a} {b}");
        let error = if a["isError"] == true { &a } else { &b };
        let error = error["content"][0]["text"].as_str().unwrap();
        assert!(
            error.to_lowercase().contains("revision") && error.contains("1"),
            "{error}"
        );
    });
}

#[test]
fn closing_releases_a_slot_without_discarding_other_canvases() {
    let dir = TestDir::new("rdi-pixel-capacity");
    let live = live(dir.join("exports"));
    let ids: Vec<_> = (0..32).map(|_| create(&live)).collect();
    let err = live.wire(
        PROJECT,
        json!({"action":"create","width":1,"height":1,"kind":"item"}),
        true,
    );
    assert!(err.contains("limit 32"));
    live.wire(PROJECT, json!({"action":"close","canvas_id":ids[0]}), false);
    let next = create(&live);
    let list = live.wire(PROJECT, json!({"action":"list"}), false);
    assert!(list.contains(&next.to_string()) && list.contains(&ids[31].to_string()));
    assert!(!list.contains(&ids[0].to_string()));
}

#[cfg(any(unix, windows))]
#[test]
fn export_rejects_redirected_pixel_art_directory() {
    let dir = TestDir::new("rdi-pixel-links");
    let target = dir.join("elsewhere");
    fs::create_dir(&target).unwrap();
    let link = dir.join("pixel-art");
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .status()
            .unwrap()
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let live = live(link.join("exports"));
    let id = create(&live);
    live.wire(
        PROJECT,
        json!({"action":"export","canvas_id":id,"revision":0}),
        true,
    );
    assert!(!target.join("exports").exists());
    #[cfg(windows)]
    fs::remove_dir(&link).unwrap();
}

#[test]
fn grid_explains_temporary_keys_and_supports_copying_them_into_an_edit() {
    let dir = TestDir::new("rdi-pixel-grid");
    let live = live(dir.join("exports"));
    let id = create(&live);
    live.wire(
        EDIT,
        json!({
            "canvas_id":id, "revision":0, "ops":[{"op":"set","points":[[0,0,"#336699"]]}]
        }),
        false,
    );
    let args = json!({"source":format!("canvas:{id}"),"mode":"grid"});
    let grid = inspect_text(&live, args.clone(), id, 1);
    let key = grid["rows"][0].as_str().unwrap()[..1].to_owned();
    assert!(
        grid["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("Temporary keys {key}"))
    );
    live.wire(
        EDIT,
        json!({
            "canvas_id":id, "revision":1, "palette":grid["palette"],
            "ops":[{"op":"set","points":[[1,0,key]]}]
        }),
        false,
    );
    let after = inspect_text(&live, args, id, 2);
    assert!(after.get("hint").is_none());
    assert_eq!(after["rows"][0], format!("{key}{key}."));
}

fn export_path(reply: &str) -> PathBuf {
    PathBuf::from(reply.rsplit_once("\npath=").unwrap().1)
}

fn inspect_png(live: &Live, args: Value) -> image::RgbaImage {
    let result = wire_result(live, INSPECT, args);
    let bytes = STANDARD
        .decode(result["content"][1]["data"].as_str().unwrap())
        .unwrap();
    image::load_from_memory(&bytes).unwrap().to_rgba8()
}

#[test]
fn layer_history_and_project_round_trip_survive_a_fresh_store() {
    let dir = TestDir::new("rdipx-roundtrip");
    let exports = dir.join("exports");
    let first = live(exports.clone());
    let id = create(&first);
    let source = format!("canvas:{id}");
    let save =
        |rev| json!({"action":"save","canvas_id":id,"revision":rev,"path":"icons/one.rdipx"});
    first.wire(EDIT,json!({"canvas_id":id,"revision":0,"palette":{"a":"#FF0000"},"ops":[{"op":"fill","x":0,"y":0,"color":"a"}]}),false);
    first.wire(EDIT,json!({"canvas_id":id,"revision":1,"layer":"spark","ops":[{"op":"layer_create","name":"spark","opacity":128},{"op":"set","points":[[2,0,"#FFFFFF"]]}]}),false);
    let meta = inspect_text(&first, json!({"source":source}), id, 2);
    assert_eq!(meta["layers"][1]["name"], "spark");
    assert_eq!(meta["history"]["undo"], 2);
    assert_eq!(meta["saved_palette"]["a"], "#FF0000");
    let sample = json!({"source":source,"mode":"sample","points":[[2,0]]});
    let color = |rev| inspect_text(&first, sample.clone(), id, rev)["points"][0]["color"].clone();
    assert_eq!(color(2), "#FF8080");
    first.wire(
        PROJECT,
        json!({"action":"undo","canvas_id":id,"revision":2}),
        false,
    );
    assert_eq!(color(3), "#FF0000");
    first.wire(
        PROJECT,
        json!({"action":"redo","canvas_id":id,"revision":3}),
        false,
    );
    assert_eq!(color(4), "#FF8080");
    first.wire(PROJECT, save(3), true);
    first.wire(PROJECT, save(4), false);
    let path = dir.join("projects/pixelart/icons/one.rdipx");
    assert!(path.is_file());
    let other = live(exports);
    let open = json!({"action":"open","path":"icons/one.rdipx"});
    let second = canvas_id(&other.wire(PROJECT, open.clone(), false));
    assert_ne!(second, id);
    let data = inspect_text(
        &other,
        json!({"source":format!("canvas:{second}")}),
        second,
        4,
    );
    assert_eq!(data["history"]["undo"], 0);
    assert_eq!(data["layers"], meta["layers"]);
    assert_eq!(data["top_colors"], meta["top_colors"]);
    assert!(
        other
            .wire(PROJECT, json!({"action":"list","saved":true}), false)
            .contains("icons/one.rdipx")
    );
    first.wire(
        EDIT,
        json!({"canvas_id":id,"revision":4,"ops":[{"op":"clear"}]}),
        false,
    );
    first.wire(PROJECT, save(5), false);
    let last = fs::read(&path).unwrap();
    let conflict = other.wire(
        PROJECT,
        json!({"action":"save","canvas_id":second,"revision":4}),
        true,
    );
    assert!(conflict.contains("changed on disk"), "{conflict}");
    assert_eq!(last, fs::read(&path).unwrap());
    other.wire(
        PROJECT,
        json!({"action":"save","canvas_id":second,"revision":4,"path":"copy.rdipx"}),
        false,
    );
    other.wire(PROJECT, open, false);
    fs::write(&path, &last[..last.len() / 2]).unwrap();
    other.wire(
        PROJECT,
        json!({"action":"open","path":"icons/one.rdipx"}),
        true,
    );
    assert!(dir.join("projects/pixelart/copy.rdipx").is_file());
}

#[test]
fn imports_references_and_reuses_palettes_without_leaking_reference_pixels() {
    use std::io::Write;
    let dir = TestDir::new("rdipx-reference");
    let live = live(dir.join("exports"));
    let library = dir.join("library");
    fs::create_dir(&library).unwrap();
    let image = image::RgbaImage::from_pixel(3, 2, image::Rgba([4u8, 8, 12, 255]));
    image.save(library.join("guide.png")).unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create_new(library.join("guide.jar")).unwrap());
    zip.start_file("assets/a.png", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&fs::read(library.join("guide.png")).unwrap())
        .unwrap();
    zip.finish().unwrap();
    let id = create(&live);
    let source = format!("canvas:{id}");
    live.wire(PROJECT,json!({"action":"import_layer","canvas_id":id,"revision":0,"layer_name":"ref","source":"archive:guide.jar!assets/a.png"}),false);
    let meta = inspect_text(
        &live,
        json!({"source":source,"include_reference":true}),
        id,
        1,
    );
    assert_eq!(meta["layers"][0]["locked"], true);
    assert_eq!(meta["palette"]["c1"], "#04080C");
    live.wire(
        EDIT,
        json!({"canvas_id":id,"revision":1,"layer":"ref","ops":[{"op":"clear"}]}),
        true,
    );
    assert_eq!(
        inspect_text(&live, json!({"source":source}), id, 1)["nontransparent_pixels"],
        0
    );
    live.wire(
        PROJECT,
        json!({"action":"export","canvas_id":id,"revision":1}),
        true,
    );
    live.wire(EDIT,json!({"canvas_id":id,"revision":1,"palette":{"ice":"#BBDDFF"},"ops":[{"op":"set","points":[[1,0,"ice"]]}]}),false);
    let next = create(&live);
    live.wire(EDIT,json!({"canvas_id":next,"revision":0,"palette_source":source,"ops":[{"op":"blit","src_source":source,"dst_x":0,"dst_y":0},{"op":"set","points":[[0,0,"ice"]]}]}),false);
    let path = export_path(&live.wire(
        PROJECT,
        json!({"action":"export","canvas_id":next,"revision":1}),
        false,
    ));
    assert_eq!(
        image::open(path).unwrap().to_rgba8().into_raw(),
        [
            [187, 221, 255, 255],
            [187, 221, 255, 255],
            [0; 4],
            [0; 4],
            [0; 4],
            [0; 4]
        ]
        .concat()
    );
    let larger = canvas_id(&live.wire(
        PROJECT,
        json!({"action":"create","kind":"generic","width":5,"height":3}),
        false,
    ));
    let offset = |x| json!({"action":"import_layer","canvas_id":larger,"revision":0,"x":x,"y":1,"layer_name":"offset","source":"file:guide.png"});
    live.wire(PROJECT, offset(3), true);
    live.wire(PROJECT, offset(2), false);
    let meta = inspect_text(
        &live,
        json!({"source":format!("canvas:{larger}"),"layer":"offset"}),
        larger,
        1,
    );
    assert_eq!(meta["bbox"], json!([2, 1, 3, 2]));
    let raw = live.wire(
        INSPECT,
        json!({"mode":"palette","source":"file:guide.png"}),
        false,
    );
    assert!(raw.contains("#04080C"));
    for input in [
        "archive:guide.jar!../assets/a.png",
        "file:../guide.png",
        "file:C:/guide.png",
        "file:library/../../anything",
        "archive:versions/../foo.jar!a.png",
    ] {
        live.wire(INSPECT, json!({"source":input}), true);
    }
}

#[test]
fn checks_views_animation_and_batch_resource_export() {
    use std::io::Read;
    let dir = TestDir::new("rdipx-animated");
    let live = live(dir.join("exports"));
    let id = canvas_id(&live.wire(
        PROJECT,
        json!({"action":"create","kind":"block","width":16,"height":16}),
        false,
    ));
    let source = format!("canvas:{id}");
    live.wire(EDIT,json!({"canvas_id":id,"revision":0,"ops":[
        {"op":"bevel_rect","x":0,"y":0,"w":8,"h":8,"fill":"#654321","light":"#FFDDAA","dark":"#100000"},
        {"op":"repeat_grid","src_region":[0,0,8,8],"dst_x":0,"dst_y":0,"cols":2,"rows":2},
        {"op":"define_region","name":"slot","rect":[0,0,8,8]},
        {"op":"frame_update","frame":0,"duration_ticks":3},
        {"op":"frame_add","duplicate_from":0,"duration_ticks":7}
    ]}),false);
    live.wire(EDIT,json!({"canvas_id":id,"revision":1,"frame":1,"ops":[{"op":"replace_color","from":"#654321","to":"#005566"}]}),false);
    for mode in [
        "grayscale",
        "silhouette",
        "item_slot",
        "block_iso",
        "atlas_preview",
        "anim_strip",
        "onion_skin",
        "compare",
        "diff",
    ] {
        let image = inspect_png(&live, json!({"source":source,"mode":mode,"frame":1}));
        assert!(image.width() >= 16 && image.height() >= 16);
    }
    let layout = json!({"width":8,"height":8,"parts":[["slot",0,0]]});
    let assembled = inspect_png(
        &live,
        json!({"source":source,"mode":"atlas_preview","layout":layout}),
    );
    assert_eq!(assembled.get_pixel(80, 80).0, [101, 67, 33, 255]);
    let first = inspect_png(&live, json!({"source":source,"mode":"visual"}));
    assert_eq!(
        first,
        inspect_png(&live, json!({"source":source,"mode":"visual","frame":0}))
    );
    let item =
        json!({"resource":"test:block/metal","canvas_id":id,"revision":2,"export_atlas":true});
    for bad in [
        json!([item, item]),
        json!([{"canvas_id":id,"revision":1,"resource":"test:block/stale"}]),
        json!([{"canvas_id":id,"revision":2,"resource":"test:../unsafe"}]),
    ] {
        live.wire(
            PROJECT,
            json!({"action":"export_pack","assets":bad,"pack_format":15}),
            true,
        );
    }
    assert!(!dir.join("exports").exists());
    let path = export_path(&live.wire(
        PROJECT,
        json!({"action":"export_pack","pack_format":15,"assets":[item]}),
        false,
    ));
    let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    assert_eq!(zip.len(), 4);
    let mut bytes = Vec::new();
    zip.by_name("assets/test/textures/block/metal.png")
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    let strip = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(strip.dimensions(), (16, 32));
    assert_eq!(strip.get_pixel(3, 3).0, [101, 67, 33, 255]);
    assert_eq!(strip.get_pixel(3, 19).0, [0, 85, 102, 255]);
    let mut read =
        |name: &str| serde_json::from_reader::<_, Value>(zip.by_name(name).unwrap()).unwrap();
    assert_eq!(read("pack.mcmeta")["pack"]["pack_format"], 15);
    assert_eq!(
        read("assets/test/textures/block/metal.atlas.json")["regions"]["slot"],
        json!([0, 0, 8, 8])
    );
    assert_eq!(
        read("assets/test/textures/block/metal.png.mcmeta")["animation"]["frames"],
        json!([{"index":0,"time":3},{"index":1,"time":7}])
    );
}

#[test]
fn private_projects_require_the_original_account_and_project() {
    let dir = TestDir::new("rdipx-private");
    let (mut context, ui) = context_with_ui();
    context.pixel = Arc::new(Store::new(dir.join("exports")));
    let live = Live::with_context(context);
    let project = Uuid::now_v7();
    let create = json!({"action":"create","width":10,"height":10,"kind":"generic","modpack_project_id":project});
    live.wire(PROJECT, create.clone(), true);
    let account = |uid| {
        crate::api::Client::for_test(
            crate::api::server::ServerApi::with_token("http://127.0.0.1:1", "offline"),
            uid,
            "Offline",
        )
    };
    *ui.account.lock().unwrap() = Some((account("owner"), "Owner".into()));
    let id = canvas_id(&live.wire(PROJECT, create, false));
    let source = format!("canvas:{id}");
    live.wire(PROJECT,json!({"action":"save","modpack_project_id":project,"canvas_id":id,"revision":0,"path":"art.rdipx"}),false);
    live.wire(INSPECT, json!({"source":source}), true);
    live.wire(
        INSPECT,
        json!({"source":source,"modpack_project_id":Uuid::now_v7()}),
        true,
    );
    *ui.account.lock().unwrap() = Some((account("second"), "Second".into()));
    live.wire(
        INSPECT,
        json!({"source":source,"modpack_project_id":project}),
        true,
    );
    live.wire(
        PROJECT,
        json!({"action":"open","modpack_project_id":project,"path":"art.rdipx"}),
        true,
    );
    assert_eq!(
        live.wire(
            PROJECT,
            json!({"action":"list","modpack_project_id":project,"saved":true}),
            false
        ),
        "[]"
    );
    *ui.account.lock().unwrap() = None;
    live.wire(
        PROJECT,
        json!({"action":"close","modpack_project_id":project,"canvas_id":id}),
        true,
    );
}

#[test]
fn export_binding_is_validated_and_survives_reopen() {
    let dir = TestDir::new("rdipx-names");
    let live = live(dir.join("exports"));
    let build = |name: &str| json!({"action":"create","kind":"generic","width":512,"height":1,"export_path":name});
    for name in [
        "C:/out.png",
        "/absolute.png",
        "..//escape.png",
        "icons/../out.png",
        "bad\\file.png",
        "sub/CON.png",
        "a:b.png",
        "no.txt",
    ] {
        live.wire(PROJECT, build(name), true);
    }
    let id = canvas_id(&live.wire(PROJECT, build("icons/one.png"), false));
    live.wire(
        EDIT,
        json!({"canvas_id":id,"revision":0,"ops":[{"op":"set","points":[[511,0,"#336699"]]}]}),
        false,
    );
    live.wire(
        PROJECT,
        json!({"action":"save","canvas_id":id,"revision":1,"path":"one.rdipx"}),
        false,
    );
    let next = canvas_id(&live.wire(PROJECT, json!({"action":"open","path":"one.rdipx"}), false));
    let export = json!({"action":"export","canvas_id":next,"revision":1});
    let path = export_path(&live.wire(PROJECT, export.clone(), false));
    assert!(path.starts_with(dir.join("exports")) && path.ends_with("icons/one.png"));
    assert_eq!(
        image::open(&path).unwrap().to_rgba8().get_pixel(511, 0).0,
        [51, 102, 153, 255]
    );
    let second = export_path(&live.wire(PROJECT, export, false));
    assert_ne!(path, second);
    assert_eq!(fs::read(path).unwrap(), fs::read(second).unwrap());
}
