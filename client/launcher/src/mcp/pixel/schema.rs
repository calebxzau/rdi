use super::*;

fn schema(required: &[&str], mut properties: Value) -> Value {
    properties["modpack_project_id"] = json!({"type":"string","format":"uuid","description":"Optional signed-in project scope. Repeat on each call."});
    json!({"type":"object","additionalProperties":false,"required":required,"properties":properties})
}

pub(in crate::mcp) fn project_schema() -> Value {
    let id = json!({"type":"string","format":"uuid"});
    let revision = json!({"type":"integer","minimum":0});
    let side = json!({"type":"integer","minimum":1,"maximum":512});
    let asset = json!({"type":"object","additionalProperties":false,"required":["canvas_id","revision","resource"],
        "properties":{"canvas_id":id,"revision":revision,"resource":{"type":"string","description":"namespace:item/name, no .png"},
        "mcmeta":{"type":"object"},"export_atlas":{"type":"boolean"}}});
    schema(
        &["action"],
        json!({
            "action":{"enum":["create","list","open","save","close","import_layer","undo","redo","export","export_pack","help"]},
            "canvas_id":id,"revision":revision,"width":side,"height":side,"kind":{"enum":["item","block","ui_atlas","generic"]},
            "quality":{"enum":["low","medium","high"],"description":"Create item/block at 16x16, 32x32 or 64x64 (default high). For custom sizes supply width and height instead."},
            "source":{"type":"string"},"layer_name":{"type":"string"},"x":{"type":"integer","minimum":0},"y":{"type":"integer","minimum":0},"role":{"enum":["normal","reference"]},
            "frame":{"type":"integer","minimum":0},"steps":{"type":"integer","minimum":1,"maximum":50},
            "path":{"type":"string","description":"Relative .rdipx name"},"saved":{"type":"boolean"},
            "topic":{"enum":["ops","ui_blit","mc_specs","projects","inspect"]},
            "export_path":{"type":"string"},"export_atlas":{"type":"boolean"},"mcmeta":{"type":"object"},
            "assets":{"type":"array","minItems":1,"maxItems":32,"items":asset},
            "pack_format":{"type":"integer","minimum":1},"description":{"type":"string"}
        }),
    )
}

pub(in crate::mcp) fn edit_schema() -> Value {
    schema(
        &["canvas_id", "revision", "ops"],
        json!({
            "canvas_id":{"type":"string","format":"uuid"},"revision":{"type":"integer","minimum":0},
            "frame":{"type":"integer","minimum":0},"layer":{"type":"string"},
            "palette_source":{"type":"string"},"palette":{"type":"object","additionalProperties":{"type":"string"}},
            "ops":{"type":"array","minItems":1,"maxItems":128,
                "items":{"type":"object","required":["op"],"properties":{"op":{"enum":[
                    "grid","set","line","rect","fill","replace_color","flip","clear","ellipse","outline","wrap_shift","move_region",
                    "rotate","blit","bevel_rect","repeat_grid","nine_slice","define_region","layer_create","layer_update",
                    "layer_delete","layer_merge_down","frame_add","frame_update","frame_delete","frame_reorder"
                ]}}}}
        }),
    )
}

pub(in crate::mcp) fn inspect_schema() -> Value {
    schema(
        &["source"],
        json!({
            "source":{"type":"string","description":"canvas:<id>, file:<relative name> or archive:<jar/zip>!<entry>"},
            "mode":{"enum":["meta","palette","grid","sample","native","visual","tile_3x3","compare","diff","grayscale","silhouette","item_slot","block_iso","atlas_preview","anim_strip","onion_skin"],"default":"meta"},
            "other":{"type":"string","description":"Comparison baseline, default previous edit"},
            "layout":{"type":"object","description":"atlas_preview only: width, height, parts [[name,x,y],...]."},
            "layer":{"type":"string"},"frame":{"type":"integer","minimum":0},
            "region":{"type":"array","minItems":4,"maxItems":4,"items":{"type":"integer","minimum":0}},
            "points":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"integer","minimum":0}}},
            "include_reference":{"type":"boolean"},"show_grid":{"type":"boolean"},"max_palette":{"type":"integer","minimum":1,"maximum":64}
        }),
    )
}

pub(super) fn help(topic: Option<&str>) -> Result<&'static str> {
    Ok(match topic {
        None => START,
        Some("ops") => OPS,
        Some("ui_blit") => GUI,
        Some("mc_specs") => MC,
        Some("projects") => PROJECTS,
        Some("inspect") => INSPECT,
        _ => bail!("Choose topic ops, ui_blit, mc_specs, projects or inspect"),
    })
}

const START: &str = "Create with action=create and kind=item|block|ui_atlas|generic. For item and block, omit dimensions and use quality=low (16x16), medium (32x32) or high (64x64, default). For custom dimensions, ui_atlas or generic, supply both width and height (1..512) and omit quality. Start on layer base, frame 0. Edit using canvas_id, current revision, optional palette and 1..128 ops. Every batch is atomic. Coordinates start at top left. Rectangles are [x,y,width,height]. Colors are #RRGGBB, #RRGGBB/AA, transparent, or named keys. For example, include {\"palette\":{\"g\":\"#81FFD0\"},\"ops\":[{\"op\":\"grid\",\"x\":0,\"y\":0,\"rows\":[\".g\",\"gg\"],\"skip_transparent\":true}]}.
Inspect source=canvas:<id> in visual mode after drafting. Check the silhouette and recognizable shapes at native size. Preserve intentional symmetry, straight edges and tip slopes when shading. Use grayscale to check light and shadow, tile_3x3 for blocks. Locate pixels with region and show_grid=true, grid or sample. Use compare after refining to catch changes in shape or highlights. Review a clean visual before export. Text-only agents can use meta, grid and sample.
Save with action=save, canvas_id, revision and path ending in .rdipx before close or exit. Export writes PNG, export_pack writes a resource ZIP. Use action=help with topic ops, ui_blit, projects, inspect or mc_specs (frames and exports).";

const OPS: &str = "Supply op and its fields in each object. Edit targets layer by name (default first unlocked normal layer), frame index (default 0). Palette has up to 64 keys, ASCII letters, digits or _, length 1..16. Updating a key leaves previous pixels unchanged. Use palette_source to copy keys from a canvas or project. Explicit palette entries win. A dot clears a pixel only inside grid rows. Use transparent elsewhere.
grid: x,y,rows (1..64 each axis, . clears), mirror_x?,mirror_y?,skip_transparent?
set: points [[x,y,color],...]. line: x0,y0,x1,y1,color. rect or ellipse: x,y,w,h,fill?,stroke?
fill: x,y,color,contiguous? (default true). replace_color: from,to,region?,all_layers? (unlocked, selected frame)
outline: color,mode? (4way or 8way),inside?
flip: axis (x or y),region?
clear: region?
wrap_shift: dx,dy signed
move_region: region,dst_x,dst_y
rotate: degrees (90,180,270 clockwise),region? anchored top left
layer_create: name,role? (normal/reference),opacity? (0..255),blend_mode? (normal/multiply/screen/add),index? (bottom=0)
layer_update: name,visible?,locked?,opacity?,blend_mode?,rename?,move_to?
layer_delete or layer_merge_down: name. For a new layer supply its name as edit layer, put layer_create first and draw in the same batch. See ui_blit and mc_specs for more ops.";

const GUI: &str = "Use [x,y,w,h] rectangles. Omit src_source to copy from the current layer. External sources use an export snapshot, frame 0.
blit: src_source?,src_region?,dst_x,dst_y,blend? (boolean, false replaces, true composites source over destination)
bevel_rect: x,y,w,h,fill,light,dark,corner? (color),inset? (true for a slot)
repeat_grid: src_region,dst_x,dst_y,cols,rows,gap_x?,gap_y?. For example, draw one slot then use {\"op\":\"repeat_grid\",\"src_region\":[19,149,24,24],\"dst_x\":19,\"dst_y\":149,\"cols\":9,\"rows\":3,\"gap_y\":4}
nine_slice: src_source?,src_region?,border [left,top,right,bottom],dst [x,y,w,h]
define_region: name,rect. Inspect atlas_preview for numbered outlines, or pass layout with width, height and parts [[name,x,y],...] to assemble the GUI. Use export_atlas=true to include a .atlas.json index of these rectangles.";

const PROJECTS: &str = "list shows active canvases. saved=true lists .rdipx paths. create can take a same-size source and export_path (relative PNG name saved in the project). open takes path. close takes canvas_id and discards unsaved work. save, import_layer, undo, redo and export require canvas_id and current revision. First save needs path. Subsequent saves check for disk changes. A different path saves as a new project. Undo/redo use steps (1..50) while open. import_layer takes source, layer_name, frame?, role? (default locked reference). Place smaller images at x,y (default 0,0). The whole image must fit. Export omits reference and hidden layers. Independent projects work offline. For private work repeat modpack_project_id on every call under the same signed-in account. See inspect for image sources.";

const INSPECT: &str = "Use canvas:<id>, file:<name>.rdipx for saved projects, file:<name> for PNG/JPEG/WebP in pixel-art/library, archive:<name>.jar!assets/namespace/textures/item/example.png for library JAR/ZIP, or archive:versions/<version>/<file>.jar!<entry> under mc/versions. Only relative paths with / are accepted.
meta gives bounds, named layers, frames and regions. palette returns editable colors, max_palette 1..64. grid reads at most 1024 pixels and 32 colors. For 64x64 textures, request regions up to 32x32. Copy temporary keys into palette. sample requires points [[x,y],...] (1..64). Use frame and layer to isolate raw pixels. include_reference adds visible reference layers.
Use native for exact RGBA PNG pixels without guides (up to 1024 per side). visual, tile_3x3, grayscale, silhouette, compare and diff support region and optional show_grid. compare and diff default to the previous edit or use other as a baseline source. Also try item_slot, block_iso, atlas_preview, onion_skin and anim_strip.";

const MC: &str = "Up to 256 frames, width × height × frames <= 262144. Edit a frame by zero-based index. frame_add(duration_ticks?,duplicate_from?) appends. Use frame_delete(frame), frame_reorder(frame,move_to) and frame_update(frame,duration_ticks). Preview via anim_strip and onion_skin.
export takes canvas_id,revision,export_path? (relative .png in a new directory),export_atlas?,mcmeta? (frametime, interpolate, gui_scaling). Animation exports a vertical strip plus .png.mcmeta. Explicit frame durations in ticks take priority over frametime. gui_scaling uses type stretch, tile or nine_slice with width,height and border as required. Check blocks with tile_3x3.
export_pack takes the target Minecraft resource pack_format integer, description? and assets, e.g. [{\"canvas_id\":\"<id>\",\"revision\":2,\"resource\":\"example:item/titanium_sword\"}]. Optional mcmeta and export_atlas per entry. Use an existing resource location to override a texture. New names require matching models or mod code. No game instance is changed.";
