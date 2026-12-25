// mongosh --norc --file restore-modpack-times.js (connect to the database named in the backup)
// Run beside kotlin-before-6.8.6.jsonl. Default = preview. RDI_TIME_MODE=apply writes.
// Undo a single run: RDI_TIME_LOG=<its journal> RDI_TIME_MODE=undo-preview (then undo).
// Keep the original JSONL. The journal contains only the affected version keys and times.
const fs = require("fs");
const crypto = require("crypto");
const env = process.env;
const mode = env.RDI_TIME_MODE || "preview";
const undo = mode === "undo-preview" || mode === "undo";
const write = mode === "apply" || mode === "undo";
const check = (ok, message) => { if (!ok) throw new Error(message); };
const encode = value => EJSON.stringify(value, null, 0, { relaxed: false });
const parse = line => EJSON.parse(line, { relaxed: false });
const equal = (a, b) => encode(a) === encode(b);
const digest = text => crypto.createHash("sha256").update(text).digest("hex");
const key = (id, name) => JSON.stringify([id.toHexString(), name]);
const database = db.getName();
const packs = db.getCollection("modpack");

// KotlinModBackup.write hashes the UTF-8 header and records, including each LF.
function readBackup() {
    const text = fs.readFileSync(env.RDI_TIME_BACKUP || "kotlin-before-6.8.6.jsonl", "utf8");
    const lines = text.replace(/\n$/, "").split("\n");
    const footer = JSON.parse(lines.pop());
    check(footer.sha256 === digest(lines.join("\n") + "\n"), "备份SHA-256校验失败");
    const header = parse(lines.shift());
    check(Number(header.kotlinMods) === 1 && header.database === database, "备份格式或数据库名称不匹配");
    const seen = new Set();
    const rows = [];
    for (const line of lines) {
        const { collection, before, after } = parse(line);
        check(["modpack", "host"].includes(collection), "未知备份集合");
        const id = before._id.toHexString();
        check(equal(before._id, after._id) && !seen.has(collection + id), "备份身份不匹配或重复");
        seen.add(collection + id);
        if (collection === "host") continue;
        check(equal(before.mcVer, after.mcVer) && equal(before.modloader, after.modloader) &&
            Array.isArray(before.versions) && Array.isArray(after.versions) &&
            before.versions.length === after.versions.length, "整合包备份结构异常 " + id);
        rows.push({ before, after });
    }
    check(rows.length > 0, "备份没有整合包记录");
    return { rows, sha256: footer.sha256 };
}

function readJournal(sha256) {
    const record = JSON.parse(fs.readFileSync(env.RDI_TIME_LOG, "utf8"));
    check(record.database === database && record.backup === sha256 &&
        record.mode === "apply" && Array.isArray(record.entries) &&
        digest(JSON.stringify(record.entries)) === record.checksum, "修复记录不匹配");
    return new Map(record.entries.map(entry => [entry.key, entry]));
}

function saveJournal(sha256, entries) {
    const path = "modpack-times-" + mode + "-" + Date.now() + ".json";
    const text = JSON.stringify({ database, backup: sha256, mode, entries,
        checksum: digest(JSON.stringify(entries)) }, null, 2) + "\n";
    const fd = fs.openSync(path, "wx", 0o600);
    try {
        fs.writeFileSync(fd, text);
        fs.fsyncSync(fd);
    } finally {
        fs.closeSync(fd);
    }
    check(fs.readFileSync(path, "utf8") === text, "修复记录回读失败");
    print("本次写入计划已保存到 " + path);
}

function restoreTimes() {
    check(["preview", "apply", "undo-preview", "undo"].includes(mode), "未知RDI_TIME_MODE");
    check(undo === Boolean(env.RDI_TIME_LOG), "仅撤销模式需要指定RDI_TIME_LOG");
    const { rows, sha256 } = readBackup();
    const journal = undo ? readJournal(sha256) : null;
    print("数据库 " + database + "，模式 " + mode + "，备份校验通过 " + sha256);
    const plans = [];
    const entries = [];
    let unchanged = 0, skipped = 0, conflicts = 0;
    for (const { before, after } of rows) {
        const { _id, mcVer, modloader } = after;
        const current = packs.findOne({ _id }, { mcVer: 1, modloader: 1, versions: 1 });
        const updates = {};
        const versions = current ? current.versions : [];
        const expected = versions.slice();
        // Only the two backup snapshots have identical array order. The live array may have moved.
        for (const [i, migrated] of after.versions.entries()) {
            const original = before.versions[i];
            const name = migrated.name;
            const label = _id.toHexString() + " " + JSON.stringify(name);
            check(typeof name === "string" && original.name === name &&
                equal(original.modpackId, _id) && equal(migrated.modpackId, _id), "版本身份异常 " + label);
            if (equal(original.time, migrated.time)) continue;
            check(original.time?._bsontype === "Long" && migrated.time?._bsontype === "Long" &&
                equal({ ...original, time: migrated.time, mods: migrated.mods }, migrated),
                "备份包含非预期的版本变更 " + label);
            const id = key(_id, name);
            if (undo && !journal.has(id)) continue;
            const entry = { key: id, from: migrated.time.toString(), to: original.time.toString() };
            if (undo) {
                check(equal(journal.get(id), entry), "撤销记录时间不匹配 " + label);
                journal.delete(id);
            }
            const from = undo ? original.time : migrated.time;
            const to = undo ? migrated.time : original.time;
            const index = versions.findIndex(v => v.name === name);
            if (index < 0) {
                print("跳过，整合包或版本已删除 " + label);
                skipped++;
                continue;
            }
            if (!equal(current.mcVer, mcVer) || !equal(current.modloader, modloader) ||
                versions.filter(v => v.name === name).length !== 1 ||
                after.versions.filter(v => v.name === name).length !== 1) {
                print("冲突，版本重名或整合包身份变化 " + label);
                conflicts++;
                continue;
            }
            const live = versions[index];
            if (!equal(live.time, from) && !equal(live.time, to)) {
                print("跳过，时间已另行更新 " + label);
                skipped++;
                continue;
            }
            if (!equal(live, { ...migrated, time: live.time })) {
                print("冲突，版本内容发生变化 " + label);
                conflicts++;
                continue;
            }
            if (equal(live.time, to)) {
                unchanged++;
                continue;
            }
            print("计划 " + label + " " + from.toString() + " -> " + to.toString());
            entries.push({ key: id, from: from.toString(), to: to.toString() });
            updates["versions." + index + ".time"] = to;
            expected[index] = { ...live, time: to };
        }
        if (Object.keys(updates).length) plans.push({ current, updates, expected });
    }
    check(!undo || journal.size === 0, "撤销记录包含未知版本");
    print("待处理" + entries.length + "个版本，已是目标时间" + unchanged +
        "个，跳过" + skipped + "个，冲突" + conflicts + "个");
    if (!write || !entries.length) return;
    saveJournal(sha256, entries);
    for (const { current, updates, expected } of plans) {
        // Guard the entire array so edits, appends or reordering cannot redirect a numeric path.
        const { _id, mcVer, modloader, versions } = current;
        const result = packs.updateOne({ _id, mcVer, modloader, versions: { $eq: versions } },
            { $set: updates }, { collation: { locale: "simple" } });
        check(result.matchedCount === 1 && result.modifiedCount === 1,
            "并发修改，已停止，请重新预览 " + _id);
        const saved = packs.findOne({ _id }, { versions: 1 });
        check(equal(saved?.versions, expected), "写入后回读不一致，请检查 " + _id);
    }
    print("已写入并回读校验" + entries.length + "个版本，涉及" + plans.length + "个整合包");
}

restoreTimes();
