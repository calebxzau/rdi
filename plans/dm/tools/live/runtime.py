"""Run a fresh 1.20.1 live fixture with the installed loader and a remapped Core."""
import argparse
import json
from pathlib import Path
import shutil
import zipfile

import live


def build_probe(original, probe, config, mixed, forge):
    with zipfile.ZipFile(original) as core, zipfile.ZipFile(probe) as probes, \
            zipfile.ZipFile(mixed, "x", zipfile.ZIP_DEFLATED) as out:
        live.require(not any(n.startswith("ipcprobe/") for n in core.namelist()), "Core contains probes")
        for name in core.namelist():
            data = core.read(name)
            if name == "fabric.mod.json":
                fabric = json.loads(data)
                fabric["mixins"].append("ipcprobe.mixins.json")
                data = json.dumps(fabric).encode()
            if forge and name == "META-INF/MANIFEST.MF":
                data = data.replace(b"rdi.dm.client.mixins.json\r\n",
                                    b"rdi.dm.client.mixins.json,\r\n ipcprobe.mixins.json\r\n")
                live.require(b"ipcprobe.mixins.json" in data, "missing Forge mixin entry")
            out.writestr(name, data)
        for name in probes.namelist():
            if name.startswith("ipcprobe/"):
                out.writestr(name, probes.read(name))
        mixins = json.loads(config.read_bytes())
        if forge:
            mixins["refmap"] = "probe.refmap.json"
            out.writestr("probe.refmap.json", probes.read("rdi.mixins.refmap.json"))
        out.writestr("ipcprobe.mixins.json", json.dumps(mixins))
    with zipfile.ZipFile(original) as core, zipfile.ZipFile(mixed) as result:
        for cls in mixins["client"]:
            result.getinfo(f"ipcprobe/mixin/{cls}.class")
        for name in core.namelist():
            if name.endswith((".class", ".jar")):
                live.require(result.read(name) == core.read(name), f"changed Core entry {name}")


def fabric_mods(cache):
    dependencies = [
        ("net.fabricmc", "fabric-language-kotlin", "1.14.4+kotlin.2.5.0"),
        ("net.fabricmc.fabric-api", "fabric-api-base", "0.4.32+1802ada577"),
        ("net.fabricmc.fabric-api", "fabric-resource-loader-v0", "0.11.12+fb82e9d777"),
        ("net.fabricmc.fabric-api", "fabric-networking-api-v1", "1.3.15+0caff8d077"),
        ("net.fabricmc.fabric-api", "fabric-lifecycle-events-v1", "2.2.23+1802ada577"),
    ]
    for group, name, ver in dependencies:
        folder = cache / "modules-2/files-2.1" / group / name / ver
        candidates = sorted(folder.glob(f"*/{name}-{ver}.jar"))
        live.require(len(candidates) == 1, f"expected one runtime JAR in {folder}")
        yield candidates[0]


def prepare_runtime(root, probe_dir):
    meta = json.loads((root / "prepared.json").read_bytes())
    mc_version, loader = meta["runtime"]
    live.require(mc_version == "1.20.1" and loader in ("forge", "fabric"), "expected Forge or Fabric 1.20.1")
    live.require(not any((root / name).exists() for name in ("host", "guest", "rdi-probe.jar")),
                 "use a fresh live.py prepare workspace")
    forge = loader == "forge"
    module = live.REPO / f"client/mc/1.20.1-{loader}"
    mc = live.REPO / "client/launcher/run/mc"
    versions = mc / "versions"
    cache = Path.home() / ".gradle/caches"
    version = (f"1.20.1-forge-{meta['loaderVersion']}" if forge
               else f"fabric-loader-{meta['loaderVersion']}-1.20.1")
    installed = json.loads((versions / version / (version + ".json")).read_bytes())
    vanilla = json.loads((versions / "1.20.1/1.20.1.json").read_bytes())
    libs = mc / "libraries"
    vm = ["--enable-native-access=ALL-UNNAMED",
          "-Drdi.media.path=" + (live.REPO / "common/media-rs/target/release/rdi_media.dll").as_posix()]
    cp = []
    mods = []
    for lib in installed["libraries"]:
        group, name, ver, *other = lib["name"].split(":")
        cp.append(libs / group.replace(".", "/") / name / ver / ("-".join([name, ver, *other]) + ".jar"))
    for lib in vanilla["libraries"]:
        name = lib["name"]
        if "natives-" in name and not name.endswith("natives-windows"):
            continue
        if "java-objc-bridge" not in name and not name.startswith("org.ow2.asm:"):
            cp.append(libs / lib["downloads"]["artifact"]["path"])
    devcp = (root / "classpath.txt").read_text(encoding="utf-8").splitlines()[1].split(";")
    if forge:
        for arg in installed["arguments"]["jvm"]:
            vm.append(arg.replace("${library_directory}", libs.as_posix())
                      .replace("${classpath_separator}", ";").replace("${version_name}", version))
        prefixes = ("kotlin-stdlib-", "kotlinx-coroutines-", "kotlinx-serialization-", "zstd-jni-")
        vm.append("-Dlog4j2.configurationFile=" + (module / "build/moddev/clientLog4j2.xml").as_uri())
    else:
        cp.append(versions / "1.20.1/1.20.1.jar")
        prefixes = ("zstd-jni-",)
        vm.append("-Dlog4j.configurationFile=" + (module / ".gradle/loom-cache/log4j.xml").as_uri())
        mods.extend(fabric_mods(cache))
    cp.extend(Path(p) for p in devcp if Path(p).name.startswith(prefixes))
    for path in cp:
        live.require(path.is_file(), f"missing {path}")
    args = [installed["mainClass"], *installed["arguments"].get("game", []), "--gameDir", ".",
            "--version", version, "--assetsDir", (cache / "neoformruntime/assets").as_posix(),
            "--assetIndex", "5", "--width", "960", "--height", "540"]
    original = module / f"build/core-release/rdi-core-1.20.1-{loader}.jar"
    directory = probe_dir or module / "build/dm-live-probejars"
    probe = directory / f"rdi-5-mc-client-1.20.1-{loader}.jar"
    mixed = root / "rdi-probe.jar"
    build_probe(original, probe, root / "core/ipcprobe.mixins.json", mixed, forge)
    shutil.copyfile(original, root / "core.jar")
    meta["coreSha256"] = live.sha256(original)
    (root / "prepared.json").write_text(json.dumps(meta), encoding="utf-8")
    (root / "classpath.txt").write_text("-classpath\n" + ";".join(p.as_posix() for p in cp) + "\n", encoding="utf-8")
    (root / "vm.txt").write_text("\n".join(vm) + "\n", encoding="utf-8")
    (root / "program.txt").write_text("\n".join(args) + "\n", encoding="utf-8")
    print("installed loader", version, meta["coreSha256"], len(cp), "libraries", len(mods), "external mods")
    return [mixed, *mods]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    run = parser.add_subparsers(required=True).add_parser("run")
    run.add_argument("--workspace", type=Path, required=True)
    run.add_argument("--probe-dir", type=Path, help="override the module's build/dm-live-probejars")
    run.add_argument("--accounts-from", type=Path)
    run.add_argument("command", nargs=argparse.REMAINDER)
    run.set_defaults(replay=None)
    options = parser.parse_args()
    args = options.command[1:] if options.command[:1] == ["--"] else options.command
    live.require(args and Path(args[0]).is_absolute(), "use an absolute Rust test executable path")
    mods = prepare_runtime(options.workspace.resolve(strict=True), options.probe_dir)
    setup = live.game_config
    environment = live.isolated_environment

    def configure(root, role, *args):
        setup(root, role, *args)
        folder = root / role / "mods"
        folder.mkdir(exist_ok=True)
        for jar in mods:
            shutil.copyfile(jar, folder / jar.name)

    def isolated(root):
        env = environment(root)
        env.pop("MOD_CLASSES", None)
        return env

    live.game_config = configure
    live.isolated_environment = isolated
    try:
        return live.run(options)
    finally:
        live.game_config = setup
        live.isolated_environment = environment


if __name__ == "__main__":
    raise SystemExit(main())
