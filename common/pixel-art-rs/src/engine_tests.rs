use serde_json::json;

use super::*;

fn edit(document: &mut Document, layer: Option<&str>, ops: &[Value]) -> Result<Changes> {
    document.edit(
        document.revision(),
        layer,
        0,
        &Palette::new(),
        ops,
        &Sources::new(),
    )
}

#[test]
fn straight_alpha_blending_preserves_colors_over_transparent_pixels() {
    let dst = [21, 102, 233, 173];
    let src = [212, 31, 86, 149];
    for (mode, expected) in [
        (BlendMode::Normal, [95, 74, 176, 198]),
        (BlendMode::Multiply, [44, 69, 174, 198]),
        (BlendMode::Screen, [96, 98, 217, 198]),
        (BlendMode::Add, [101, 101, 220, 198]),
    ] {
        assert_eq!(blend_pixel(dst, src, mode, 132), expected);
        assert_eq!(blend_pixel(TRANSPARENT, src, mode, 132), [212, 31, 86, 77]);
        assert_eq!(blend_pixel(dst, src, mode, 0), dst);
        assert_eq!(
            blend_pixel(TRANSPARENT, [255, 0, 0, 1], mode, 1),
            TRANSPARENT
        );
    }
}

#[test]
fn creation_rename_draw_and_palette_updates_are_one_transaction() {
    let mut document = Document::new(AssetKind::UiAtlas, 2, 2).unwrap();
    let ops = [
        json!({"op":"layer_create","name":"detail"}),
        json!({"op":"layer_update","name":"detail","rename":"final"}),
        json!({"op":"set","points":[[1,0,"accent"]]}),
        json!({"op":"define_region","name":"icon","rect":[0,0,2,2]}),
    ];
    let changes = document
        .edit(
            0,
            Some("detail"),
            0,
            &Palette::from([("accent".into(), "#22AA44/80".into())]),
            &ops,
            &Sources::new(),
        )
        .unwrap();
    assert_eq!(changes.revision, 1);
    assert_eq!(changes.changed_pixels, 1);
    assert_eq!(changes.changed_bbox, Some([1, 0, 1, 1]));
    assert_eq!(document.state().regions["icon"], [0, 0, 2, 2]);
    assert_eq!(
        document
            .state()
            .render(0, Some("final"), false)
            .unwrap()
            .pixels(),
        &[TRANSPARENT, [34, 170, 68, 128], TRANSPARENT, TRANSPARENT]
    );

    let before = document.state().clone();
    let result = document.edit(
        1,
        Some("final"),
        0,
        &Palette::from([("other".into(), "#010203".into())]),
        &[
            json!({"op":"set","points":[[0,0,"other"]]}),
            json!({"op":"layer_update","name":"final","visible":null}),
        ],
        &Sources::new(),
    );
    assert!(result.unwrap_err().to_string().starts_with("ops[1]:"));
    assert_eq!(document.state(), &before);
    assert_eq!(document.revision(), 1);
    assert_eq!(document.history_depth(), (1, 0));

    document.undo(1, 1).unwrap();
    assert!(document.state().palette.is_empty());
    assert!(document.state().regions.is_empty());
    assert!(document.state().cels.is_empty());
    document.redo(2, 1).unwrap();
    assert_eq!(document.state(), &before);
    assert_eq!(document.revision(), 3);
    assert!(document.undo(1, 1).is_err());
    assert!(document.undo(3, 2).is_err());
    assert_eq!(document.state(), &before);
    document.undo(3, 1).unwrap();
    edit(&mut document, None, &[json!({"op":"clear"})]).unwrap();
    assert!(document.redo(5, 1).is_err());
}

#[test]
fn reference_layer_is_isolated_and_lock_protects_it_from_edits() {
    let reference = Canvas::from_pixels(2, 1, vec![[255, 0, 0, 255]; 2]).unwrap();
    let mut document = Document::new(AssetKind::Item, 2, 1).unwrap();
    document
        .import_layer(0, "source", LayerRole::Reference, 0, &reference)
        .unwrap();
    assert_eq!(
        document.state().render(0, None, true).unwrap().pixels(),
        reference.pixels()
    );
    assert_eq!(
        document.state().render(0, None, false).unwrap().pixels(),
        &[TRANSPARENT; 2]
    );

    edit(
        &mut document,
        None,
        &[json!({"op":"set","points":[[0,0,"#FF0000"]]})],
    )
    .unwrap();
    assert!(edit(&mut document, Some("source"), &[json!({"op":"clear"})]).is_err());
    assert!(edit(&mut document, Some("typo"), &[json!({"op":"clear"})]).is_err());
    edit(
        &mut document,
        None,
        &[
            json!({"op":"replace_color","from":"#FF0000","to":"#0000FF","all_layers":true}),
            json!({"op":"layer_update","name":"source","visible":false}),
        ],
    )
    .unwrap();
    let state = document.state();
    assert_eq!(
        state.render(0, None, true).unwrap().pixels(),
        &[[0, 0, 255, 255], TRANSPARENT]
    );
    assert_eq!(
        state.render(0, Some("source"), false).unwrap().pixels(),
        reference.pixels()
    );
}

#[test]
fn merge_preserves_the_composite_and_rejects_an_unrepresentable_blend() {
    let mut document = Document::new(AssetKind::Item, 1, 1).unwrap();
    edit(
        &mut document,
        None,
        &[
            json!({"op":"set","points":[[0,0,"#123456"]]}),
            json!({"op":"layer_create","name":"detail","opacity":127}),
        ],
    )
    .unwrap();
    edit(
        &mut document,
        Some("detail"),
        &[json!({"op":"set","points":[[0,0,"#F5BB12/88"]]})],
    )
    .unwrap();
    let before = document.state().render(0, None, false).unwrap();
    let changes = edit(
        &mut document,
        None,
        &[json!({"op":"layer_merge_down","name":"detail"})],
    )
    .unwrap();
    assert_eq!(changes.changed_pixels, 0);
    assert_eq!(document.state().layers.len(), 1);
    assert_eq!(
        document.state().render(0, None, false).unwrap().pixels(),
        before.pixels()
    );

    edit(
        &mut document,
        None,
        &[json!({"op":"layer_create","name":"middle"})],
    )
    .unwrap();
    edit(
        &mut document,
        Some("shade"),
        &[
            json!({"op":"layer_create","name":"shade","blend_mode":"multiply"}),
            json!({"op":"set","points":[[0,0,"#808080"]]}),
        ],
    )
    .unwrap();
    let before = document.state().clone();
    let error = edit(
        &mut document,
        None,
        &[json!({"op":"layer_merge_down","name":"shade"})],
    )
    .unwrap_err();
    assert!(error.to_string().contains("change their composite"));
    assert_eq!(document.state(), &before);
}

#[test]
fn history_shares_unchanged_cels_and_drops_old_snapshots_at_memory_limit() {
    let mut document = Document::new(AssetKind::Item, 2, 2).unwrap();
    edit(
        &mut document,
        None,
        &[json!({"op":"set","points":[[0,0,"#AA0000"]]})],
    )
    .unwrap();
    let base = Arc::clone(&document.state().cels[&(0, 0)]);
    edit(
        &mut document,
        Some("new"),
        &[
            json!({"op":"layer_create","name":"new"}),
            json!({"op":"set","points":[[1,1,"#112233"]]}),
        ],
    )
    .unwrap();
    assert!(Arc::ptr_eq(&base, &document.state().cels[&(0, 0)]));
    assert!(Arc::ptr_eq(
        &base,
        &document.previous().unwrap().cels[&(0, 0)]
    ));
    edit(
        &mut document,
        None,
        &[json!({"op":"set","points":[[0,0,"#AA0000"]]})],
    )
    .unwrap();
    assert!(Arc::ptr_eq(&base, &document.state().cels[&(0, 0)]));
    edit(
        &mut document,
        None,
        &[json!({"op":"set","points":[[0,0,"#BB0000"]]})],
    )
    .unwrap();
    assert!(!Arc::ptr_eq(&base, &document.state().cels[&(0, 0)]));
    assert_eq!(base[0], [170, 0, 0, 255]);

    for _ in 0..MAX_HISTORY {
        edit(&mut document, None, &[json!({"op":"clear"})]).unwrap();
    }
    assert_eq!(document.history_depth(), (MAX_HISTORY, 0));

    let mut document = Document::new(AssetKind::Block, 512, 512).unwrap();
    let mut next = document.state().clone();
    next.add_layer("overlay", LayerRole::Normal, 255, BlendMode::Normal, 1)
        .unwrap();
    for revision in 1..=34 {
        for layer in 0..=1 {
            let pixels = vec![[revision as u8, 0, 0, 255]; next.area()];
            next.cels.insert((layer, 0), Arc::new(pixels));
        }
        document.commit(next.clone(), revision);
    }
    assert_eq!(document.history_depth(), (31, 0));
    document.undo(34, 31).unwrap();
    assert_eq!(document.state().cels[&(0, 0)][0], [3, 0, 0, 255]);
    assert_eq!(document.history_depth(), (0, 31));
}

#[test]
fn restore_rejects_inconsistent_metadata_and_unbounded_shapes() {
    let document = Document::new(AssetKind::UiAtlas, 512, 512).unwrap();
    let mut state = document.state().clone();
    state.frames.push(Frame { duration_ticks: 1 });
    assert!(Document::restore(state, 4).is_err());

    let mut state = document.state().clone();
    state.layers.push(state.layers[0].clone());
    assert!(Document::restore(state, 4).is_err());

    let mut state = document.state().clone();
    state.cels.insert((0, 0), Arc::new(vec![TRANSPARENT]));
    assert!(Document::restore(state, 4).is_err());

    let mut state = document.state().clone();
    state.regions.insert("bad".into(), [1, 1, u32::MAX, 1]);
    assert!(Document::restore(state, 4).is_err());

    let restored = Document::restore(document.state().clone(), 4).unwrap();
    assert_eq!(restored.revision(), 4);
    assert_eq!(restored.history_depth(), (0, 0));
}
