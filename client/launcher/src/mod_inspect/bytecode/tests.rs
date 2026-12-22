use super::*;
use std::io::{Cursor, Write};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const DEFERRED: &str = "net/neoforged/neoforge/registries/DeferredRegister";
const ITEMS: &str = "net/neoforged/neoforge/registries/DeferredRegister$Items";
const BLOCKS: &str = "net/neoforged/neoforge/registries/DeferredRegister$Blocks";
const ITEM_DESC: &str = "Lnet/neoforged/neoforge/registries/DeferredRegister$Items;";
const BLOCK_DESC: &str = "Lnet/neoforged/neoforge/registries/DeferredRegister$Blocks;";
const ITEM_REGISTER: &str = "(Ljava/lang/String;)Lnet/neoforged/neoforge/registries/DeferredItem;";
const BLOCK_REGISTER: &str =
    "(Ljava/lang/String;)Lnet/neoforged/neoforge/registries/DeferredBlock;";

fn u16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend(value.to_be_bytes());
}

fn instruction(bytes: &mut Vec<u8>, opcode: u8, constant: u16) -> usize {
    let offset = bytes.len();
    bytes.push(opcode);
    if opcode == 0x12 {
        bytes.push(constant.try_into().unwrap());
    } else {
        u16(bytes, constant);
    }
    offset
}

#[derive(Default)]
struct ClassFixture {
    cp: Vec<Vec<u8>>,
    fields: Vec<Vec<u8>>,
    methods: Vec<Vec<u8>>,
    attributes: Vec<Vec<u8>>,
}

impl ClassFixture {
    fn add(&mut self, entry: Vec<u8>) -> u16 {
        self.cp.push(entry);
        self.cp.len().try_into().unwrap()
    }

    fn utf(&mut self, value: &str) -> u16 {
        self.utf_bytes(value.as_bytes())
    }

    fn utf_bytes(&mut self, value: &[u8]) -> u16 {
        let mut bytes = vec![1];
        u16(&mut bytes, value.len() as u16);
        bytes.extend(value);
        self.add(bytes)
    }

    fn entry(&mut self, tag: u8, entries: &[u16]) -> u16 {
        let mut bytes = vec![tag];
        for &entry in entries {
            u16(&mut bytes, entry);
        }
        self.add(bytes)
    }

    fn class(&mut self, name: &str) -> u16 {
        let name = self.utf(name);
        self.entry(7, &[name])
    }

    fn string(&mut self, value: &str) -> u16 {
        let value = self.utf(value);
        self.entry(8, &[value])
    }

    fn reference(&mut self, tag: u8, owner: &str, name: &str, descriptor: &str) -> u16 {
        let owner = self.class(owner);
        let name = self.utf(name);
        let descriptor = self.utf(descriptor);
        let nt = self.entry(12, &[name, descriptor]);
        self.entry(tag, &[owner, nt])
    }

    fn attribute(&mut self, name: &str, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        u16(&mut bytes, self.utf(name));
        bytes.extend((data.len() as u32).to_be_bytes());
        bytes.extend(data);
        bytes
    }

    fn member(&mut self, flags: u16, name: &str, desc: &str, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = Vec::new();
        u16(&mut bytes, flags);
        u16(&mut bytes, self.utf(name));
        u16(&mut bytes, self.utf(desc));
        u16(&mut bytes, attrs.len() as u16);
        for attr in attrs {
            bytes.extend(attr);
        }
        bytes
    }

    fn field(&mut self, name: &str, desc: &str) {
        let field = self.member(0x0019, name, desc, &[]);
        self.fields.push(field);
    }

    fn method(&mut self, name: &str, desc: &str, code: &[u8]) {
        let mut body = vec![0, 8, 0, 4]; // max_stack and max_locals
        body.extend((code.len() as u32).to_be_bytes());
        body.extend(code);
        body.extend([0, 0, 0, 0]); // exception table and nested attributes
        let code = self.attribute("Code", &body);
        let method = self.member(0x0009, name, desc, &[code]);
        self.methods.push(method);
    }

    fn finish(mut self, name: &str) -> Vec<u8> {
        let this = self.class(name);
        let parent = self.class("java/lang/Object");
        let mut bytes = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 65];
        u16(&mut bytes, self.cp.len() as u16 + 1);
        for entry in self.cp {
            bytes.extend(entry);
        }
        for value in [0x0021, this, parent, 0] {
            u16(&mut bytes, value);
        }
        for part in [self.fields, self.methods, self.attributes] {
            u16(&mut bytes, part.len() as u16);
            for entry in part {
                bytes.extend(entry);
            }
        }
        bytes
    }
}

fn scan_fixture(entries: &[(&str, &[u8])], args: Value) -> ScanContext {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    let mut jar = JarReader::from_bytes(zip.finish().unwrap().into_inner()).unwrap();
    let mut ctx = ScanContext::default();
    validate(&args).unwrap();
    scan(&mut jar, &mut ctx, &args).unwrap();
    ctx
}

#[test]
fn validates_exact_jvm_filters_and_view_ownership() {
    for args in [
        json!({"view":"calls", "class_name":"sample.Test$Nested", "method":"<init>"}),
        json!({"view":"members", "class_name":"sample/Test$Nested"}),
        json!({"view":"registrations", "kind":"block", "resource_id":"test:gear"}),
        json!({"view":"annotations", "class_name":"sample.Test", "method":"run"}),
    ] {
        assert!(validate(&args).is_ok(), "{args}");
    }
    for args in [
        json!({"view":"classes", "class_name":"sample.Test"}),
        json!({"view":"calls", "resource_id":"test:gear"}),
        json!({"view":"members", "method":"tick", "class_name":"sample.Test"}),
        json!({"view":"strings", "method":"tick"}),
        json!({"view":"calls", "class_name":"sample/Test..Other"}),
        json!({"view":"calls", "class_name":"sample//Test"}),
        json!({"view":"calls", "class_name":"sample/Test", "method":"tick/extra"}),
        json!({"view":"calls", "class_name":"sample/Test", "method":"tick(I)V"}),
        json!({"view":"annotations", "class_name":null}),
    ] {
        assert!(validate(&args).is_err(), "{args}");
    }
}

#[test]
fn checks_declarations_overloads_calls_and_modified_utf8_strings() {
    let mut class = ClassFixture::default();
    class.field("speed", "J");
    let called = class.reference(10, "sample/Motor", "extractEnergy", "()V");
    let string = class.utf_bytes(&[b'A', 0xc0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xba, 0x80]);
    let string = class.entry(8, &[string]);
    class.string("unused constant");
    // SIPUSH operands resemble a call. LOOKUPSWITCH has three alignment bytes.
    let mut code = vec![0x11, 0xb8, called as u8, 0x57, 0xab];
    code.extend([0, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0]);
    let call_offset = instruction(&mut code, 0xb8, called);
    let string_offset = instruction(&mut code, 0x13, string);
    code.extend([0x57, 0xb1]);
    class.method("tick", "()V", &code);
    class.method("tick", "(I)V", &[0xb1]);
    let bytes = class.finish("sample/Test$Nested");
    let jar = [(
        "BOOT-INF/classes/sample/Test$Nested.class",
        bytes.as_slice(),
    )];

    let classes = scan_fixture(&jar, json!({"view":"classes", "query":"test$nested"}));
    assert_eq!(classes.results[0]["class_name"], "sample.Test$Nested");
    assert_eq!(classes.results[0]["super_class"], "java.lang.Object");
    assert_eq!(classes.results[0]["major_version"], 65);
    let members = scan_fixture(
        &jar,
        json!({"view":"members", "class_name":"sample/Test$Nested"}),
    );
    assert_eq!(members.results.len(), 3);
    assert_eq!(members.results[0]["member_type"], "field");
    assert_eq!(members.results[1]["descriptor"], "()V");
    assert_eq!(members.results[2]["descriptor"], "(I)V");
    let calls = scan_fixture(
        &jar,
        json!({"view":"calls", "class_name":"sample.Test$Nested", "method":"tick", "query":"#EXTRACTenergy"}),
    );
    assert_eq!(calls.results.len(), 1);
    assert_eq!(calls.results[0]["offset"], call_offset);
    assert_eq!(calls.results[0]["target"], "sample.Motor#extractEnergy()V");
    let strings = scan_fixture(&jar, json!({"view":"strings", "query":"🚀"}));
    assert_eq!(strings.results.len(), 1);
    assert_eq!(strings.results[0]["snippet"], "🚀");
    assert_eq!(strings.results[0]["offset"], string_offset);
    assert_eq!(strings.results[0]["instruction"], "ldc_w");
    assert!(
        scan_fixture(&jar, json!({"view":"strings", "query":"unused"}))
            .results
            .is_empty()
    );
}

fn registration_fixture(conflicting: bool) -> (Vec<u8>, usize, usize) {
    let mut class = ClassFixture::default();
    let owner = "sample/Registrations";
    class.field("ITEMS", ITEM_DESC);
    class.field("BLOCKS", BLOCK_DESC);
    let items = class.reference(9, owner, "ITEMS", ITEM_DESC);
    let items_duplicate = class.reference(9, owner, "ITEMS", ITEM_DESC);
    let blocks = class.reference(9, owner, "BLOCKS", BLOCK_DESC);
    let create_item = class.reference(
        10,
        DEFERRED,
        "createItems",
        &format!("(Ljava/lang/String;){ITEM_DESC}"),
    );
    let create_block = class.reference(
        10,
        DEFERRED,
        "createBlocks",
        &format!("(Ljava/lang/String;){BLOCK_DESC}"),
    );
    let register_item = class.reference(10, ITEMS, "registerSimpleItem", ITEM_REGISTER);
    let register_block = class.reference(10, BLOCKS, "registerSimpleBlock", BLOCK_REGISTER);
    let register_bus = class.reference(
        10,
        ITEMS,
        "register",
        "(Lnet/neoforged/bus/api/IEventBus;)V",
    );
    let unrelated = class.reference(
        10,
        "other/DeferredRegister$Items",
        "registerSimpleItem",
        ITEM_REGISTER,
    );
    let wrong_desc = class.reference(10, ITEMS, "registerSimpleItem", "(Ljava/lang/String;)V");
    let generated = class.reference(10, "sample/Names", "generate", "()Ljava/lang/String;");
    let namespace = class.string("sample");
    let item_name = class.string("motor");
    let block_name = class.string("housing");
    let mut init = Vec::new();
    instruction(&mut init, 0x12, namespace);
    let factory_offset = instruction(&mut init, 0xb8, create_item);
    instruction(&mut init, 0xb3, items);
    if conflicting {
        instruction(&mut init, 0x12, namespace);
        instruction(&mut init, 0xb8, create_item);
        instruction(&mut init, 0xb3, items_duplicate);
    }
    instruction(&mut init, 0x12, namespace);
    instruction(&mut init, 0xb8, create_block);
    instruction(&mut init, 0xb3, blocks);
    instruction(&mut init, 0xb2, items);
    instruction(&mut init, 0x12, item_name);
    let item_offset = instruction(&mut init, 0xb6, register_item);
    init.push(0x57);
    instruction(&mut init, 0xb2, blocks);
    instruction(&mut init, 0x12, block_name);
    instruction(&mut init, 0xb6, register_block);
    init.extend([0x57, 0xb1]);
    class.method("<clinit>", "()V", &init);

    let mut method = Vec::new();
    instruction(&mut method, 0xb2, items);
    method.push(0x4b); // astore_0
    method.push(0x2a); // aload_0
    instruction(&mut method, 0x12, item_name);
    instruction(&mut method, 0xb6, register_item);
    method.push(0x57);
    instruction(&mut method, 0xb2, items);
    instruction(&mut method, 0xb8, generated);
    instruction(&mut method, 0xb6, register_item);
    method.extend([0x57, 0x01, 0x01]);
    instruction(&mut method, 0xb6, register_bus);
    method.push(0x01);
    instruction(&mut method, 0x12, item_name);
    instruction(&mut method, 0xb6, unrelated);
    method.extend([0x57, 0x01]);
    instruction(&mut method, 0x12, item_name);
    instruction(&mut method, 0xb6, wrong_desc);
    method.push(0xb1);
    class.method("more", "()V", &method);

    let mut branch = vec![0x03, 0x99, 0, 12];
    instruction(&mut branch, 0xb2, items);
    instruction(&mut branch, 0x12, item_name);
    instruction(&mut branch, 0xb6, register_item);
    branch.extend([0x57, 0xb1]);
    class.method("conditional", "()V", &branch);
    (class.finish(owner), factory_offset, item_offset)
}

#[test]
fn proves_registrar_identity_and_counts_unresolved_calls_without_guessing() {
    let (bytes, factory_offset, item_offset) = registration_fixture(false);
    let jar = [("sample/Registrations.class", bytes.as_slice())];
    let results = scan_fixture(&jar, json!({"view":"registrations"}));
    assert_eq!(results.results.len(), 5);
    assert_eq!(results.coverage.unresolved, 2);
    assert!(!results.coverage.complete);
    let first = &results.results[0];
    assert_eq!(first["resource_id"], "sample:motor");
    assert_eq!(first["offset"], item_offset);
    assert_eq!(first["registrar"]["offset"], factory_offset);
    assert_eq!(first["registrar"]["field"], "ITEMS");
    assert_eq!(results.results[1]["kind"], "block");
    assert_eq!(results.results[1]["resource_id"], "sample:housing");
    assert_eq!(results.results[2]["resource_id"], "sample:motor");
    assert_eq!(results.results[3]["reason"], "unproven_registry_name");
    assert_eq!(results.results[4]["reason"], "branch_or_exception_handler");
    assert!(results.results[4]["resource_id"].is_null());

    let exact = scan_fixture(
        &jar,
        json!({"view":"registrations", "resource_id":"sample:motor"}),
    );
    assert_eq!(exact.coverage.unresolved, 2);
    assert_eq!(exact.results.len(), 2);
    let block = scan_fixture(
        &jar,
        json!({"view":"registrations", "kind":"block", "resource_id":"sample:housing"}),
    );
    assert_eq!(block.results.len(), 1);
    assert_eq!(block.coverage.unresolved, 0);
    assert!(block.coverage.complete);

    let (bytes, _, _) = registration_fixture(true);
    let jar = [("sample/Registrations.class", bytes.as_slice())];
    let conflict = scan_fixture(&jar, json!({"view":"registrations", "kind":"item"}));
    assert_eq!(conflict.coverage.unresolved, 4);
    assert!(
        conflict
            .results
            .iter()
            .all(|row| row["resource_id"].is_null())
    );
    assert_eq!(conflict.results[0]["known_name"], "motor");
    assert_eq!(conflict.results[0]["reason"], "unproven_registrar");
}

#[test]
fn reports_damaged_and_multi_release_classes_with_reliable_matches() {
    let mut class = ClassFixture::default();
    let called = class.reference(10, "sample/Called", "run", "()V");
    let mut code = Vec::new();
    instruction(&mut code, 0xb8, called);
    code.push(0xb1);
    class.method("work", "()V", &code);
    let good = class.finish("sample/Good");
    let mut bad = ClassFixture::default();
    bad.method("bad", "()V", &[0xb8]);
    let bad = bad.finish("sample/Bad");
    let jar = [
        ("sample/Good.class", good.as_slice()),
        ("sample/Truncated.class", &good[..12]),
        ("sample/Bad.class", bad.as_slice()),
        (
            "META-INF/versions/21/sample/Alternate.class",
            good.as_slice(),
        ),
    ];
    let results = scan_fixture(&jar, json!({"view":"calls"}));
    assert_eq!(results.results.len(), 1);
    assert_eq!(results.coverage.skipped, 3);
    assert!(!results.coverage.complete);
    assert!(
        results
            .issues
            .iter()
            .any(|issue| issue["code"] == "multi_release_skipped")
    );
    assert!(
        results
            .issues
            .iter()
            .any(|issue| issue["code"] == "malformed_class" && issue["count"] == 2)
    );
}

#[test]
fn reads_declaration_and_parameter_annotation_attributes() {
    let mut class = ClassFixture::default();
    let type_index = class.utf("Lsample/Subscribe$Meta;");
    let value_name = class.utf("value");
    let value = class.utf("world");
    let mut annotation = Vec::new();
    for constant in [1, type_index, 1, value_name] {
        u16(&mut annotation, constant);
    }
    annotation.push(b's');
    u16(&mut annotation, value);
    let visible = class.attribute("RuntimeVisibleAnnotations", &annotation);
    class.attributes.push(visible);
    let mut parameters = vec![1];
    parameters.extend(annotation);
    let invisible = class.attribute("RuntimeInvisibleParameterAnnotations", &parameters);
    let method = class.member(0x0401, "run", "(Ljava/lang/String;)V", &[invisible]);
    class.methods.push(method);
    let bytes = class.finish("sample/Annotations");
    let zip = [("sample/Annotations.class", bytes.as_slice())];
    let results = scan_fixture(&zip, json!({"view":"annotations", "query":"subscribe"}));
    assert_eq!(results.results.len(), 2);
    assert_eq!(results.results[0]["location"], "class");
    assert_eq!(results.results[0]["annotation"], "sample.Subscribe$Meta");
    assert_eq!(results.results[0]["values"][0]["value"]["value"], "world");
    assert_eq!(results.results[1]["location"], "parameter");
    assert_eq!(results.results[1]["parameter_index"], 0);
    let method = scan_fixture(
        &zip,
        json!({"view":"annotations", "class_name":"sample.Annotations", "method":"run"}),
    );
    assert_eq!(method.results.len(), 1);
    assert_eq!(
        method.results[0]["attribute"],
        "RuntimeInvisibleParameterAnnotations"
    );
}

#[test]
fn kind_filter_keeps_unknown_registrations_in_coverage_only() {
    let mut class = ClassFixture::default();
    let target = class.reference(10, DEFERRED, "register",
        "(Ljava/lang/String;Ljava/util/function/Supplier;)Lnet/neoforged/neoforge/registries/DeferredHolder;");
    let literal = class.string("known_name");
    let mut code = vec![0x2a];
    instruction(&mut code, 0x12, literal);
    code.push(0x2b);
    let offset = instruction(&mut code, 0xb6, target);
    code.extend([0x57, 0xb1]);
    class.method(
        "external",
        "(Lnet/neoforged/neoforge/registries/DeferredRegister;Ljava/util/function/Supplier;)V",
        &code,
    );
    let bytes = class.finish("sample/External");
    let jar = [("sample/External.class", bytes.as_slice())];
    let unfiltered = scan_fixture(&jar, json!({"view":"registrations"}));
    assert_eq!(unfiltered.results[0]["known_name"], "known_name");
    assert_eq!(unfiltered.results[0]["offset"], offset);
    assert!(unfiltered.results[0]["kind"].is_null());
    assert!(unfiltered.results[0]["resource_id"].is_null());
    let filtered = scan_fixture(&jar, json!({"view":"registrations", "kind":"item"}));
    assert!(filtered.results.is_empty());
    assert_eq!(filtered.coverage.unresolved, 1);
    assert!(!filtered.coverage.complete);
}
