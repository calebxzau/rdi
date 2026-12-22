use super::*;
use std::io::{Cursor, Write};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn jar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, contents) in entries {
        zip.start_file(*path, SimpleFileOptions::default()).unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn inspect(entries: &[(&str, &[u8])], args: Value) -> ScanContext {
    validate(&args).unwrap();
    let mut jar = JarReader::from_bytes(jar_bytes(entries)).unwrap();
    let mut ctx = ScanContext::default();
    scan(&mut jar, &mut ctx, &args).unwrap();
    ctx
}

#[test]
fn file_view_validation_and_text_only_directory() {
    assert!(validate(&json!({"view":"read","path":"docs/notes.MD"})).is_ok());
    for args in [
        json!({"view":"metadata","query":"motor"}),
        json!({"view":"entries","kind":"item"}),
        json!({"view":"entries","section":null}),
        json!({"view":"read","path":"readme.txt","limit":1}),
        json!({"view":"read","path":"docs/../readme.txt"}),
        json!({"view":"read","path":"C:/readme.txt"}),
        json!({"view":"read","path":"evil.class"}),
        json!({"view":"read","path":"nested.jar"}),
        json!({"view":"read","path":format!("{}.txt", "文".repeat(170))}),
        json!({"view":"read"}),
        json!({"view":"resources","section":"loot_tables"}),
    ] {
        assert!(validate(&args).is_err(), "{args}");
    }
    let files: &[(&str, &[u8])] = &[
        ("docs/Notes.MD", "段落🌱".as_bytes()),
        ("docs/Notes.bin", b"no"),
        ("Fake.txt", b"PK\x03\x04"),
        ("empty.txt", b""),
    ];
    let listed = inspect(files, json!({"view":"entries","query":"NOTES"}));
    assert_eq!(listed.coverage.scanned, 4);
    assert_eq!(listed.results.len(), 2);
    assert_eq!(
        listed.results[0],
        json!({"path":"docs/Notes.MD","size":10,"readable":true})
    );
    assert_eq!(listed.results[1]["readable"], false);
    let text = inspect(files, json!({"view":"read","path":"docs/Notes.MD"}));
    assert_eq!(
        text.results,
        [json!({"offset":0,"path":"docs/Notes.MD","text":"段落🌱"})]
    );

    let mut jar = JarReader::from_bytes(jar_bytes(files)).unwrap();
    for (path, code) in [
        ("Fake.txt", "unreadable_entry"),
        ("docs/notes.md", "entry_not_found"),
    ] {
        let error = scan(
            &mut jar,
            &mut ScanContext::default(),
            &json!({"view":"read","path":path}),
        )
        .err()
        .expect("exact text read must fail");
        assert_eq!(error.code, code);
    }
}

#[test]
fn neo_metadata_preserves_placeholders_and_direct_dependency_sources() {
    let source = br#"
[[mods]]
modId = "example"
displayName = "Example"
version = "${file.jarVersion}"
[[mods]]
modId = "library"
[[dependencies.example]]
modId = "dependency"
type = "required"
versionRange = "[1.2,2)"
ordering = "AFTER"
side = "BOTH"
"#;
    let ctx = inspect(&[(METADATA, source)], json!({"view":"metadata"}));
    assert!(ctx.coverage.complete);
    assert_eq!(ctx.results.len(), 3);
    assert_eq!(ctx.results[0]["version"], "${file.jarVersion}");
    assert_eq!(ctx.results[0]["pointer"], "/mods/0");
    assert_eq!(ctx.results[1]["dependency_id"], "dependency");
    assert_eq!(ctx.results[1]["version_range"], "[1.2,2)");
    assert_eq!(ctx.results[1]["pointer"], "/dependencies/example/0");
    assert_eq!(ctx.results[2]["mod_id"], "library");
    let old = inspect(
        &[("META-INF/mods.toml", source)],
        json!({"view":"metadata"}),
    );
    assert!(old.results.is_empty());
}

#[test]
fn translation_model_and_blockstate_evidence_stays_distinct() {
    let entries: &[(&str, &[u8])] = &[
        (
            "assets/main/lang/zh_cn.json",
            r#"{"item.example.motor":"电动机","item.example.gear.motor":"齿轮电机","menu.main/title~key":"标题"}"#.as_bytes(),
        ),
        ("assets/example/models/item/motor.json", br#"{"parent":"minecraft:item/generated"}"#),
        ("assets/example/blockstates/motor.json", br#"{"variants":{"":{"model":"external:block/machine"}}}"#),
        ("assets/example/blockstates/damaged.json", b"{bad json"),
    ];
    let translation = inspect(entries, json!({"section":"lang","query":"电动机"}));
    assert_eq!(translation.results.len(), 1);
    assert_eq!(translation.results[0]["resource_id"], "example:motor");
    assert_eq!(translation.results[0]["language"], "zh_cn");
    assert_eq!(translation.results[0]["snippet"], "电动机");
    let ambiguous = inspect(
        entries,
        json!({"section":"lang","resource_id":"example:gear/motor"}),
    );
    assert!(ambiguous.results.is_empty());
    assert_eq!(ambiguous.coverage.unresolved, 1);
    let title = inspect(entries, json!({"section":"lang","query":"标题"}));
    assert!(title.results[0]["resource_id"].is_null());
    assert_eq!(title.results[0]["pointer"], "/menu.main~1title~0key");
    let exact = inspect(entries, json!({"resource_id":"example:motor"}));
    assert_eq!(exact.results.len(), 3);
    assert_eq!(exact.results[1]["evidence"], "item_model");
    assert_eq!(exact.results[2]["kind"], "block");
    assert_eq!(exact.coverage.skipped, 1);
    assert!(!exact.coverage.complete);
    let reference = inspect(
        entries,
        json!({"section":"blockstate","query":"EXTERNAL:BLOCK"}),
    );
    assert_eq!(reference.results[0]["resource_id"], "example:motor");
    assert_eq!(
        reference.results[0]["matched_reference"],
        "external:block/machine"
    );
}

#[test]
fn recipes_tags_and_loot_preserve_roles_conditions_and_namespaces() {
    let entries: &[(&str, &[u8])] = &[
        (
            "data/example/recipe/nested/motor.json",
            br##"{"neoforge:conditions":[{"type":"neoforge:mod_loaded","modid":"external"}],
                 "neoforge:value":{"type":"minecraft:crafting_shaped","pattern":["#"],
                    "key":{"#":[{"item":"external:cable"},{"tag":"common:wires"}]},
                    "result":{"id":"example:motor","count":2}}}"##,
        ),
        (
            "data/example/recipe/custom.json",
            br#"{"type":"external:special","ingredients":[{"item":"example:motor"}]}"#,
        ),
        ("data/example/recipes/legacy.json", br#"{"type":"minecraft:smelting"}"#),
        (
            "data/example/tags/item/machines.json",
            br##"{"replace":true,"values":["external:device",{"id":"#external:tag","required":false}]}"##,
        ),
        (
            "data/example/loot_table/blocks/motor.json",
            br#"{"type":"minecraft:block","pools":[{"conditions":[{"condition":"minecraft:survives_explosion"}],
                "entries":[{"type":"minecraft:alternatives","conditions":[{}],"children":[
                    {"type":"minecraft:item","name":"external:device","conditions":[{}]},
                    {"type":"minecraft:loot_table","value":"example:loot"}]}]}]}"#,
        ),
    ];
    let recipe = inspect(
        entries,
        json!({"section":"recipe","resource_id":"example:motor","kind":"item"}),
    );
    assert_eq!(recipe.results.len(), 1);
    let row = &recipe.results[0];
    assert_eq!(row["recipe_id"], "example:nested/motor");
    assert_eq!(row["evidence"], "recipe_output");
    assert_eq!(row["count"], 2);
    assert_eq!(row["condition_pointers"], json!(["/neoforge:conditions"]));
    assert_eq!(row["pointer"], "/neoforge:value/result");
    assert_eq!(recipe.coverage.unresolved, 1);

    let input = inspect(
        entries,
        json!({"section":"recipe","query":"external:cable"}),
    );
    assert!(input.coverage.complete);
    assert_eq!(input.results[0]["resource_id"], "external:cable");
    assert_eq!(input.results[0]["evidence"], "recipe_input");
    assert_eq!(input.results[0]["pointer"], "/neoforge:value/key/#/0");
    let custom = inspect(entries, json!({"section":"recipe","query":"EXAMPLE:MOTOR"}));
    assert!(
        custom
            .results
            .iter()
            .any(|r| r["evidence"] == "reference" && r["resource_id"].is_null())
    );
    let tags = inspect(entries, json!({"section":"tag"}));
    assert_eq!(tags.results[0]["resource_id"], "external:device");
    assert_eq!(tags.results[1]["tag_id"], "external:tag");
    assert_eq!(tags.results[1]["containing_tag_id"], "example:machines");
    assert_eq!(tags.results[1]["replace"], true);
    assert_eq!(tags.results[1]["required"], false);
    assert!(tags.results[1]["resource_id"].is_null());
    let loot = inspect(entries, json!({"section":"loot_table"}));
    assert_eq!(loot.results[0]["loot_table_id"], "example:blocks/motor");
    assert_eq!(loot.results[0]["resource_id"], "external:device");
    assert_eq!(
        loot.results[0]["condition_pointers"],
        json!([
            "/pools/0/conditions",
            "/pools/0/entries/0/conditions",
            "/pools/0/entries/0/children/0/conditions",
        ])
    );
    assert_eq!(loot.results[1]["referenced_loot_table_id"], "example:loot");
    assert!(loot.results[1]["resource_id"].is_null());
}

#[test]
fn duplicate_entries_do_not_yield_text() {
    let mut bytes = jar_bytes(&[("one.txt", b"one"), ("two.txt", b"two")]);
    // The writer refuses duplicates. Rename the second file in both ZIP headers.
    while let Some(index) = bytes.windows(7).position(|name| name == b"two.txt") {
        bytes[index..index + 7].copy_from_slice(b"one.txt");
    }
    let mut jar = JarReader::from_bytes(bytes).unwrap();
    let error = scan(
        &mut jar,
        &mut ScanContext::default(),
        &json!({"view":"read","path":"one.txt"}),
    )
    .err()
    .expect("duplicate entry must fail closed");
    assert_eq!(error.code, "ambiguous_entry");
}
