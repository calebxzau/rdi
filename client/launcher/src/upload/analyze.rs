//! Draft-only preflight. Cache file facts, rebuild the two dependency graphs on every run.
use super::{
    bytecode,
    drafts::{Draft, side_name},
    prepare,
    server_pack::ServerExtra,
    testrun,
};
use crate::{
    digests::{Algorithm, hash},
    pack_install::mods::{Mod, Side},
    tasks::Cancellation,
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Cursor, Read, Seek},
    path::{Path, PathBuf},
    time::Instant,
};

const SCANNER_VERSION: i64 = 2;
#[derive(Default, Serialize, Deserialize)]
struct Facts {
    code: bytecode::Code,
    ids: BTreeMap<String, String>,
    bundled: BTreeSet<String>,
    deps: Vec<Dependency>,
    has_content: bool,
    partial: usize,
    mixins: Vec<String>,
    nested: Vec<String>,
    declared: Option<Side>,
}
#[derive(Serialize, Deserialize)]
struct Dependency {
    id: String,
    range: String,
    side: String,
    fabric: bool,
}
struct File {
    slug: String,
    side: Side,
    path: PathBuf,
    embedded: bool,
}
struct Item {
    file: File,
    sha: String,
    facts: Facts,
}

#[derive(Clone)]
pub struct Input {
    pub source: PathBuf,
    pub cache: PathBuf,
    pub mods: Vec<Mod>,
    pub server: Vec<ServerExtra>,
    pub mc: String,
    pub loader: String,
}
impl Input {
    pub fn from_draft(d: &mut Draft) -> Result<Self> {
        let cache = d.cache.clone();
        let mc = crate::import::scanner::version_label(&d.summary.mc_version).to_owned();
        let loader = d.summary.loader.clone();
        let p = d.pack_mut()?;
        Ok(Self {
            source: p.loaded.source_dir.clone(),
            cache,
            mods: testrun::run_mods(&p.mods, p.fabric),
            server: p
                .server
                .as_ref()
                .map(|s| s.loaded.extras.clone())
                .unwrap_or_default(),
            mc,
            loader,
        })
    }
}
fn metadata(name: &str, bytes: &[u8], f: &mut Facts) -> Result<()> {
    let raw = std::str::from_utf8(bytes)?;
    if name.ends_with("mods.toml") {
        let t: toml::Table = toml::from_str(raw)?;
        for m in t
            .get("mods")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if let Some(id) = m.get("modId").and_then(|v| v.as_str()) {
                f.ids.insert(
                    id.to_lowercase(),
                    m.get("version")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .into(),
                );
            }
        }
        if let Some(deps) = t.get("dependencies").and_then(|v| v.as_table()) {
            for dep in deps.values().filter_map(|v| v.as_array()).flatten() {
                let field = |k: &str| dep.get(k).and_then(|v| v.as_str()).unwrap_or_default();
                if (dep.get("mandatory").and_then(|v| v.as_bool()) == Some(true)
                    || field("type") == "required")
                    && !field("modId").is_empty()
                {
                    f.deps.push(Dependency {
                        id: field("modId").to_lowercase(),
                        range: field("versionRange").into(),
                        side: field("side").to_ascii_lowercase(),
                        fabric: false,
                    });
                }
            }
        }
    } else if name == "fabric.mod.json" {
        let t: Value = serde_json::from_str(raw)?;
        if let Some(id) = t["id"].as_str() {
            f.ids.insert(
                id.to_lowercase(),
                t["version"].as_str().unwrap_or_default().into(),
            );
        }
        f.declared = match t["environment"].as_str() {
            Some("client") => Some(Side::Client),
            Some("server") => Some(Side::Server),
            _ => None,
        };
        for (id, v) in t["depends"].as_object().into_iter().flatten() {
            f.deps.push(Dependency {
                id: id.to_lowercase(),
                range: v.to_string(),
                side: String::new(),
                fabric: true,
            });
        }
    } else if name.ends_with("mixins.json") || name.ends_with("mixin.json") {
        let t: Value = serde_json::from_str(raw)?;
        for item in t["mixins"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if item.to_ascii_lowercase().contains("client") && f.mixins.len() < 10 {
                f.mixins.push(format!("{name}: {item}"));
            }
        }
    }
    Ok(())
}
fn scan_zip<R: Read + Seek>(
    source: R,
    f: &mut Facts,
    c: &Cancellation,
    depth: usize,
    budget: &mut u64,
) -> Result<()> {
    let mut z = zip::ZipArchive::new(source)?;
    ensure!(z.len() <= 150_000, "too many entries");
    let mut manifest = String::new();
    let mut forge = None;
    let mut fabric = None;
    let mut buf = Vec::new();
    for index in 0..z.len() {
        if index % 128 == 0 {
            c.check()?;
        }
        let entry = z.by_index_raw(index)?;
        let name = entry.name();
        if name.starts_with("data/")
            && name.ends_with(".json")
            && (name.contains("/loot_tables/blocks/") || name.contains("/recipes/"))
        {
            f.has_content = true;
        }
        let class = name.ends_with(".class") && !name.starts_with("META-INF/versions/");
        let nested = name.ends_with(".jar")
            && (name.starts_with("META-INF/jarjar/") || name.starts_with("META-INF/jars/"));
        if !(class
            || nested
            || matches!(
                name,
                "META-INF/MANIFEST.MF"
                    | "META-INF/mods.toml"
                    | "META-INF/neoforge.mods.toml"
                    | "fabric.mod.json"
            )
            || name.ends_with("mixins.json")
            || name.ends_with("mixin.json"))
        {
            continue;
        }
        let limit = if nested {
            32 << 20
        } else if class {
            4 << 20
        } else {
            1 << 20
        };
        if entry.size() > limit || nested && depth >= 2 || name.len() > 512 {
            f.partial += 1;
            continue;
        }
        let name = name.to_owned();
        drop(entry);
        buf.clear();
        let max = limit.min(*budget);
        z.by_index(index)?.take(max + 1).read_to_end(&mut buf)?;
        ensure!(buf.len() as u64 <= max, "JAR analysis limit exceeded");
        *budget -= buf.len() as u64;
        if class {
            if let Err(e) = bytecode::scan(&buf, &mut f.code) {
                tracing::debug!(%name,%e,"class scan incomplete");
                f.partial += 1;
            }
        } else if nested {
            if f.nested.len() >= 128 {
                f.partial += 1;
                continue;
            }
            f.nested.push(name);
            let mut child = Facts::default();
            if let Err(e) = scan_zip(
                Cursor::new(buf.as_slice()),
                &mut child,
                c,
                depth + 1,
                budget,
            ) {
                tracing::debug!(%e,"nested JAR scan incomplete");
                f.partial += 1;
            }
            // The loader may select one embedded library across many providers.
            // Never attribute its own IDs, predicates or registrations to the outer mod.
            f.bundled.extend(child.ids.into_keys());
            f.bundled.extend(child.bundled);
            f.partial += child.partial;
            f.code.classes += child.code.classes;
        } else if name == "META-INF/MANIFEST.MF" {
            manifest = String::from_utf8_lossy(&buf)
                .lines()
                .find_map(|s| s.strip_prefix("Implementation-Version: "))
                .unwrap_or_default()
                .trim()
                .into();
        } else if name.ends_with("mods.toml") {
            if forge.is_none() || name.contains("neoforge") {
                forge = Some((name, buf.clone()));
            }
        } else if name == "fabric.mod.json" {
            fabric = Some((name, buf.clone()));
        } else if metadata(&name, &buf, f).is_err() {
            f.partial += 1;
        }
    }
    if let Some((name, data)) = forge.or(fabric) {
        metadata(&name, &data, f)?;
        for v in f.ids.values_mut() {
            if v == "${file.jarVersion}" {
                *v = manifest.clone();
            }
        }
    }
    if f.ids.len() == 1
        && let Some(id) = f.ids.keys().next()
    {
        for ch in &mut f.code.channels {
            if let Some(path) = ch.name.as_deref().and_then(|v| v.strip_prefix("?:")) {
                ch.name = Some(format!("{id}:{path} (inferred)"));
            }
        }
    }
    Ok(())
}

fn inspect(
    file: &File,
    db: Option<&Connection>,
    c: &Cancellation,
) -> Result<(String, Facts, bool)> {
    let meta = file.path.metadata()?;
    let key = (!file.embedded)
        .then(|| file.path.file_name()?.to_str())
        .flatten();
    let stamp = meta
        .modified()
        .ok()
        .and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|v| v.as_nanos().to_string());
    let saved: Option<String> = if let (Some(db), Some(key), Some(stamp)) = (db, key, &stamp) {
        db.query_row(
            "SELECT sha1 FROM mod_scan_file WHERE digest=? AND bytes=? AND modified=?",
            params![key, meta.len() as i64, stamp],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let sha = match saved {
        Some(sha) => sha,
        None => {
            let sha = hash(&file.path, Algorithm::Sha1, c)?;
            if let (Some(db), Some(key), Some(stamp)) = (db, key, &stamp)
                && let Err(e) = db.execute(
                    "INSERT OR REPLACE INTO mod_scan_file VALUES(?,?,?,?)",
                    params![key, meta.len() as i64, stamp, sha],
                )
            {
                tracing::warn!(%e,"无法保存Mod文件索引");
            }
            sha
        }
    };
    if let Some(db) = db {
        let row: Option<String> = db
            .query_row(
                "SELECT facts FROM mod_bytecode_scan WHERE sha1=?1 AND scanner_version=?2",
                params![sha, SCANNER_VERSION],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(row) = row
            && let Ok(facts) = serde_json::from_str(&row)
        {
            return Ok((sha, facts, true));
        }
    }
    let mut facts = Facts::default();
    let mut budget = 512 << 20;
    let jar = fs::File::open(&file.path)?;
    if jar.metadata()?.len() < 64 << 20 {
        let mut bytes = Vec::new();
        jar.take(64 << 20).read_to_end(&mut bytes)?;
        scan_zip(Cursor::new(bytes), &mut facts, c, 0, &mut budget)?;
    } else {
        scan_zip(std::io::BufReader::new(jar), &mut facts, c, 0, &mut budget)?;
    }
    c.check()?;
    if let Some(db) = db
        && let Err(error) = db.execute(
            "INSERT OR REPLACE INTO mod_bytecode_scan(sha1,scanner_version,facts) VALUES(?1,?2,?3)",
            params![sha, SCANNER_VERSION, serde_json::to_string(&facts)?],
        )
    {
        tracing::warn!(%error,"无法缓存Mod扫描结果");
    }
    Ok((sha, facts, false))
}

#[derive(Default)]
struct Inventory {
    files: Vec<File>,
    bytes: u64,
    top: Vec<(u64, String)>,
    saves: u64,
    scripts: BTreeMap<String, String>,
    scripts_left: usize,
    configs: BTreeSet<String>,
}
impl Inventory {
    fn walk(&mut self, root: &Path, dir: &Path, c: &Cancellation, depth: usize) -> Result<()> {
        ensure!(depth <= 64, "draft directory too deep");
        for entry in fs::read_dir(dir)? {
            c.check()?;
            let entry = entry?;
            let ty = entry.file_type()?;
            let p = entry.path();
            if ty.is_dir() {
                self.walk(root, &p, c, depth + 1)?;
                continue;
            }
            if !ty.is_file() {
                continue;
            }
            let n = super::reader::relative(root, &p);
            let size = entry.metadata()?.len();
            self.bytes += size;
            self.top.push((size, n.clone()));
            if self.top.len() > 40 {
                self.top.sort_unstable_by(|a, b| b.cmp(a));
                self.top.truncate(20);
            }
            let path = n.strip_prefix("overrides/").unwrap_or(&n);
            if path.starts_with("saves/") || path.starts_with("world/") {
                self.saves += size;
            }
            let client = path.starts_with("client-overrides/")
                || entry.file_name().to_string_lossy().starts_with("C$$_");
            if let Some(jar) = path
                .strip_prefix("client-overrides/")
                .unwrap_or(path)
                .strip_prefix("mods/")
                && !jar.contains('/')
                && jar.to_ascii_lowercase().ends_with(".jar")
            {
                self.files.push(File {
                    slug: jar.to_string(),
                    path: p,
                    side: if client { Side::Client } else { Side::Both },
                    embedded: true,
                });
            } else if (path.starts_with("kubejs/server_scripts/")
                || path.starts_with("kubejs/data/")
                || path.starts_with("config/ftbquests/quests/"))
                && size <= 1 << 20
                && size as usize <= self.scripts_left
            {
                self.scripts_left -= size as usize;
                if let Ok(text) = fs::read_to_string(p) {
                    static ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                        regex::Regex::new(r#"["']([a-z0-9_]{2,64}):[a-z0-9_/.-]+"#).unwrap()
                    });
                    for id in ID.captures_iter(&text).take(5000) {
                        if self.scripts.len() < 10000 {
                            self.scripts
                                .entry(id[1].to_owned())
                                .or_insert_with(|| n.clone());
                        }
                    }
                }
            } else if path.starts_with("config/")
                && ["loading", "fancymenu", "drippy", "video", "splash"]
                    .iter()
                    .any(|s| path.to_lowercase().contains(s))
                && self.configs.len() < 20
            {
                self.configs.insert(n);
            }
        }
        Ok(())
    }
}
fn on(side: Side, target: Side) -> bool {
    side == Side::Both || side == target
}
fn report(items: &[Item], inv: &Inventory, input: &Input, issues: &mut Vec<Value>) {
    let mut bundled = BTreeSet::new();
    for item in items {
        for target in [Side::Server, Side::Client] {
            if on(item.file.side, target) {
                bundled.extend(
                    item.facts
                        .bundled
                        .iter()
                        .map(|id| (side_name(target), id.as_str())),
                );
            }
        }
    }
    let mut graph: BTreeMap<(&str, &str), Vec<&Item>> = BTreeMap::new();
    for item in items {
        for id in item.facts.ids.keys() {
            for side in [Side::Server, Side::Client] {
                if on(item.file.side, side) {
                    graph
                        .entry((side_name(side), id.as_str()))
                        .or_default()
                        .push(item);
                }
            }
        }
    }
    for ((side, id), providers) in &graph {
        if providers.len() > 1 {
            let names = providers
                .iter()
                .map(|m| m.file.slug.as_str())
                .collect::<Vec<_>>();
            issues.push(json!({"severity":"high","check":"duplicate","mod":names[0],"detail":format!("{side}: {id} provided by {}",names.join(", "))}));
        }
    }
    let mut peers: BTreeMap<&str, Vec<(&Item, &bytecode::Channel)>> = BTreeMap::new();
    for item in items {
        for ch in &item.facts.code.channels {
            if let Some(name) = ch.name.as_deref().filter(|n| !n.ends_with("(inferred)")) {
                peers.entry(name).or_default().push((item, ch));
            }
        }
    }
    for item in items {
        let f = &item.facts;
        let side = item.file.side;
        let slug = &item.file.slug;
        let mut warn = |level: &str, check: &str, msg: String| {
            issues.push(json!({"severity":level,"check":check,"mod":slug,"side":side_name(side),"detail":msg}))
        };
        if f.partial > 0 {
            warn("info", "partial", format!("{} unparsed entries", f.partial));
        }
        if side == Side::Unknown {
            warn("high", "side", "No side selected".into());
        }
        if let Some(s) = f.declared
            && s != side
        {
            warn(
                "warning",
                "environment",
                format!("fabric.mod.json declares {}", side_name(s)),
            );
        }
        for dep in &f.deps {
            if matches!(
                dep.id.as_str(),
                "forge" | "neoforge" | "fabricloader" | "java" | "minecraftforge"
            ) {
                continue;
            }
            let mut missing = Vec::new();
            for target in [Side::Client, Side::Server] {
                let label = side_name(target);
                if !on(side, target)
                    || matches!(dep.side.as_str(), "client" | "server") && dep.side != label
                {
                    continue;
                }
                let version = if dep.id == "minecraft" {
                    &input.mc
                } else if let Some(providers) = graph.get(&(label, dep.id.as_str())) {
                    &providers[0].facts.ids[&dep.id]
                } else {
                    if !bundled.contains(&(label, dep.id.as_str())) {
                        missing.push(label);
                    }
                    continue;
                };
                if !dep.fabric
                    && !version.is_empty()
                    && crate::plaza::edit::range_contains(&dep.range, version) == Some(false)
                {
                    static BUILD: std::sync::LazyLock<regex::Regex> =
                        std::sync::LazyLock::new(|| regex::Regex::new(r"\+[^,\]\)]+").unwrap());
                    let clean = BUILD.replace_all(&dep.range, "");
                    let actual = version.split('+').next().unwrap_or(version);
                    if crate::plaza::edit::range_contains(&clean, actual) == Some(false) {
                        let numeric = actual.chars().all(|c| c.is_ascii_digit() || c == '.')
                            && !clean.contains(char::is_alphabetic);
                        warn(
                            if numeric { "high" } else { "info" },
                            "version",
                            format!("{label}: {} needs {}, found {version}", dep.id, dep.range),
                        );
                    }
                }
            }
            if !missing.is_empty() {
                warn(
                    "warning",
                    "dependency",
                    format!(
                        "{}: required {} {} not found in scanned IDs; check bundled dependencies",
                        missing.join("/"),
                        dep.id,
                        dep.range
                    ),
                );
            }
        }
        for ch in &f.code.channels {
            let required = match side {
                Side::Client => ch.client_requires_server,
                Side::Server => ch.server_requires_client,
                _ => continue,
            };
            let opposite = if side == Side::Server {
                Side::Client
            } else {
                Side::Server
            };
            if let Some(name) = ch.name.as_deref()
                && let Some(matches) = peers.get(name)
                && let Some((peer, other)) = matches
                    .iter()
                    .find(|(peer, _)| on(peer.file.side, opposite))
            {
                if let (Some(a), Some(b)) = (&ch.protocol, &other.protocol)
                    && a != b
                    && required == Some(true)
                {
                    warn(
                        "high",
                        "network",
                        format!(
                            "{name}: protocol {a} differs from {} on {} ({b})",
                            peer.file.slug,
                            side_name(opposite)
                        ),
                    );
                } else {
                    warn(
                        "info",
                        "network",
                        format!(
                            "{name}: check peer {} on {}",
                            peer.file.slug,
                            side_name(opposite)
                        ),
                    );
                }
                continue;
            }
            if required != Some(false) {
                warn(
                    if required == Some(true) && !ch.conditional {
                        "high"
                    } else {
                        "info"
                    },
                    "network",
                    format!(
                        "{} {} protocol {} at {}: {}. Check registration guard and peer before changing sides",
                        ch.api,
                        ch.name.as_deref().unwrap_or(""),
                        ch.protocol.as_deref().unwrap_or("?"),
                        ch.at,
                        if required == Some(true) {
                            "strict protocol predicate"
                        } else {
                            "conditional or unresolved predicate"
                        }
                    ),
                );
            }
        }
        if matches!(side, Side::Client | Side::Server) && !f.code.registries.is_empty() {
            warn(
                if f.has_content { "high" } else { "warning" },
                "registries",
                format!(
                    "Review synchronized content: {}",
                    f.code
                        .registries
                        .iter()
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        if side == Side::Client {
            if f.has_content {
                warn(
                    "warning",
                    "content",
                    "Client JAR contains recipes or block drops".into(),
                );
            }
            for id in f.ids.keys() {
                if let Some(p) = inv.scripts.get(id)
                    && !graph.contains_key(&("server", id.as_str()))
                {
                    warn(
                        "high",
                        "scripts",
                        format!("{p} references {id}: without a scanned server provider"),
                    );
                }
            }
        }
        if side != Side::Client {
            if let Some(call) = f.code.client_calls.iter().find(|call| {
                f.code.client_calls.len() < 64
                    && !call
                        .split(" -> ")
                        .next()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains("client")
            }) {
                warn(
                    "info",
                    "client_reference",
                    format!("Check side guard: {call}"),
                );
            }
            if let Some(m) = f.mixins.first() {
                warn("info", "mixin", format!("Check common mixin list: {m}"));
            }
        }
        if f.code.major > 69 {
            warn(
                "high",
                "java",
                format!("Class version {} exceeds Java 25", f.code.major),
            );
        }
        if f.code
            .hooks
            .iter()
            .any(|s| s.contains("instrument") || s.contains("attach/"))
        {
            warn(
                "warning",
                "java",
                format!("Check Java agent compatibility: {:?}", f.code.hooks),
            );
        }
    }
}

/// Disk IO and parsing run off the UI thread, without holding the drafts lock.
pub fn run(
    input: &Input,
    db_file: &Path,
    c: &Cancellation,
    progress: &dyn Fn(usize, usize),
) -> Result<Value> {
    let start = Instant::now();
    let db = crate::data_db::open(db_file)
        .map_err(|e| tracing::warn!(%e,"Mod扫描缓存不可用"))
        .ok();
    let mut inv = Inventory {
        scripts_left: 16 << 20,
        ..Default::default()
    };
    inv.walk(&input.source, &input.source, c, 0)?;
    for extra in &input.server {
        if extra.relative.starts_with("mods/")
            && extra.relative.to_ascii_lowercase().ends_with(".jar")
        {
            inv.files.push(File {
                slug: extra.relative.clone(),
                side: Side::Server,
                path: extra.source.clone(),
                embedded: true,
            });
        }
    }
    inv.top.sort_unstable_by(|a, b| b.cmp(a));
    inv.top.truncate(20);
    let mut issues = Vec::new();
    for m in &input.mods {
        if let Some(path) = prepare::cached(&input.cache, m) {
            inv.files.push(File {
                slug: m.slug.clone(),
                side: m.side,
                path,
                embedded: false,
            });
        } else {
            issues.push(json!({"mod":m.slug,"severity":"high","check":"missing_jar","detail":"Not downloaded"}));
        }
    }
    let missing = issues.len();
    let mut items = Vec::new();
    let mut cached = 0;
    let mut partial = 0;
    let files = std::mem::take(&mut inv.files);
    let total = files.len();
    for (index, file) in files.into_iter().enumerate() {
        c.check()?;
        if index % 10 == 0 {
            progress(index, total);
        }
        match inspect(&file, db.as_ref(), c) {
            Ok((sha, facts, hit)) => {
                if hit {
                    cached += 1;
                }
                if facts.partial > 0 {
                    partial += 1;
                }
                if let Some(db) = &db {
                    let mut q=db.prepare_cached("SELECT kind, evidence FROM mod_compatibility WHERE sha1=? AND mc=? AND loader=?")?;
                    for row in q.query_map(params![sha, input.mc, input.loader], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })? {
                        let (kind, evidence) = row?;
                        issues.push(json!({"check":"history","severity":"warning","mod":file.slug,"detail":format!("{kind}: {evidence}")}));
                    }
                }
                items.push(Item { file, sha, facts });
            }
            Err(error) => {
                c.check()?;
                partial += 1;
                issues.push(json!({"mod":file.slug,"severity":"warning","check":"unreadable","detail":error.to_string()}));
            }
        }
    }
    report(&items, &inv, input, &mut issues);
    issues.sort_by_key(|r| match r["severity"].as_str() {
        Some("high") => 0,
        Some("warning") => 1,
        _ => 2,
    });
    let high = issues.iter().filter(|v| v["severity"] == "high").count();
    let classes: usize = items.iter().map(|m| m.facts.code.classes).sum();
    let rows=items.iter().map(|m|json!({"mod":m.file.slug,"side":side_name(m.file.side),"sha1":m.sha,"embedded":m.file.embedded,"bytes":m.file.path.metadata().map(|s|s.len()).unwrap_or_default(),"facts":m.facts})).collect::<Vec<_>>();
    Ok(
        json!({"summary":{"scanned":items.len(),"classes":classes,"cached":cached,"high":high,"partial":partial,"missing":missing,"elapsed_ms":start.elapsed().as_millis(),"embedded":items.iter().filter(|m|m.file.embedded).count(),"draft_bytes":inv.bytes,"save_bytes":inv.saves},
        "issues":issues,"files":rows,"largest":inv.top,"loading_configs":inv.configs}),
    )
}

pub(super) fn prepare(
    input: &Input,
    deps: &crate::pack_install::Deps,
    ctx: &crate::tasks::Context,
    db: &Path,
) -> Result<Value> {
    let missing = prepare::missing_mods(&input.cache, &input.mods);
    if !missing.is_empty() {
        super::drafts::download(deps, ctx, missing)?;
    }
    ctx.cancel.check()?;
    let mut effective = input.clone();
    prepare::apply_fabric_sides(&input.cache, &mut effective.mods, input.loader == "Fabric");
    let result = run(&effective, db, &ctx.cancel, &|i, n| {
        ctx.progress(format!("预检Mod字节码 {i}/{n}"), None)
    })?;
    ctx.event(format!("Preflight: {} JARs, {} cached, {} high-risk findings. Inspect modpack_upload_draft_query action=analyze.",result["summary"]["scanned"],result["summary"]["cached"],result["summary"]["high"]));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires RDI_SAMPLE_INDEX (slug to [side, cache filename]) and RDI_SAMPLE_CACHE"]
    fn scan_local_sample() {
        let dir = crate::test_dir::TestDir::new("upload-sample");
        let db = dir.join("data.db");
        crate::data_db::initialize(&db).unwrap();
        let cache = PathBuf::from(std::env::var("RDI_SAMPLE_CACHE").unwrap());
        let index: BTreeMap<String, [String; 2]> =
            serde_json::from_slice(&fs::read(std::env::var("RDI_SAMPLE_INDEX").unwrap()).unwrap())
                .unwrap();
        let mut mods = vec![];
        for (slug, [side, file]) in index {
            let (hash, algo) = file.split_once('.').unwrap();
            mods.push(Mod {
                slug,
                platform: if algo == "sha1" { "mr" } else { "cf" }.into(),
                project_id: "1".into(),
                file_id: "1".into(),
                hash: hash.to_string(),
                side: super::super::drafts::parse_side(&side).unwrap(),
                download_urls: vec![],
                client_only_override: false,
                client_override_replaced: false,
            });
        }
        let input = Input {
            source: dir.to_path_buf(),
            cache,
            mods,
            server: vec![],
            mc: "1.20.1".into(),
            loader: "forge".into(),
        };
        for _ in 0..2 {
            let r = run(&input, &db, &Cancellation::default(), &|_, _| {}).unwrap();
            eprintln!("{}", r["summary"]);
            for issue in r["issues"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["severity"] == "high" || v["check"] == "network")
            {
                eprintln!("{issue}");
            }
            assert_eq!(r["summary"]["scanned"], input.mods.len());
        }
    }
}

/// A concrete diagnostic and an unambiguous file reference must occur on the
/// same line. Store a short classification only, never raw logs or credentials.
pub(super) fn record_failure(
    db_file: &Path,
    input: &Input,
    report: &Value,
    state: &testrun::State,
) -> Result<usize> {
    let mut records = BTreeSet::new();
    let lines = state.lines();
    for line in state.error.iter().chain(lines.iter()) {
        let text = line.to_ascii_lowercase();
        let kind = if text.contains("deadlock") || text.contains("死锁") {
            "deadlock"
        } else if text.contains("rejected") && text.contains("channel")
            || text.contains("mismatched mod channel")
        {
            "channel"
        } else if text.contains("invalid dist") || text.contains("attempted to load class") {
            "dist"
        } else if text.contains("mixin apply failed") || text.contains("mixin failed") {
            "mixin"
        } else if text.contains("missing mandatory") || text.contains("requires version") {
            "dependency"
        } else if text.contains("duplicate mods") {
            "duplicate"
        } else if text.contains("failed to synchronize registry") {
            "registry"
        } else {
            continue;
        };
        let tokens: BTreeSet<_> = text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')))
            .collect();
        let matched: Vec<_> = report["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                let ids = &row["facts"]["ids"];
                let slug = row["mod"].as_str().unwrap_or_default();
                (slug.len() >= 3 && tokens.contains(slug.to_lowercase().as_str()))
                    || ids.as_object().is_some_and(|obj| {
                        obj.keys()
                            .any(|id| id.len() >= 3 && tokens.contains(id.as_str()))
                    })
            })
            .collect();
        if let [row] = matched.as_slice()
            && let Some(sha) = row["sha1"].as_str()
        {
            records.insert((sha, kind, row["side"].as_str().unwrap_or("?")));
        }
    }
    if records.is_empty() {
        return Ok(0);
    }
    let mut db = crate::data_db::open(db_file)?;
    let tx = db.transaction()?;
    for (sha, kind, side) in &records {
        let evidence = format!(
            "Referenced during failed {} test, side {side}. Verify against current logs.",
            state.stage.unwrap_or("startup")
        );
        tx.execute("INSERT OR REPLACE INTO mod_compatibility(sha1,loader,mc,kind,evidence,observed_at) VALUES(?,?,?,?,?,unixepoch())",params![sha,input.loader,input.mc,kind,evidence])?;
    }
    tx.commit()?;
    Ok(records.len())
}
