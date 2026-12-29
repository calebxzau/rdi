# Zstd library jar plan

**Superseded on 2026-12-29.** The [shared codec](../../mc/common/codec/README.md)
loads the launcher's per-platform runtime JAR in a private class loader. All client
Core versions share that file via `-Drdi.zstd.path`. The launcher preserves bundled
Mod dependencies. It only restores originals left by interrupted legacy sessions.

## Historical proposal from 2026-11-23

Owner decisions, 2026-11-23:

- zstd-jni will be distributed per OS and architecture, as its own library jar, separate from the
  RDI core mod.
- This plan is executed later. **Until the Slint launcher is complete, the game keeps getting
  zstd-jni the current way**: mounted on the class path, with the thinning step removing the
  zstd-jni that other mods bundle through jarjar. Do not change either before then.

Decisions D1-D4 in section 5 are still open. Step 0 is a manual check that decides whether the
rest of the plan stands.

## 1. Goal

zstd-jni leaves the game's class path. The launcher installs a small library jar for the current
platform into `mods`, right after it syncs the core mod.

Why:

- The core mod (about 4MB) is downloaded whole whenever any line changes, and players have slow
  connections. Bundling zstd-jni into it through jarjar would add its size to every core update.
- The launch code gets simpler: no class path entry for zstd and, in the end, no thinning step
  for it.

## 2. Measured sizes (zstd-jni 1.5.7-23)

| Content | Size in the jar |
|---|---|
| Official all-platform jar (18 platforms) | 6.5MB (1.5.7-11: 7.5MB) |
| Java classes (55) | 111KB |
| `win_amd64` classifier jar | 531KB |
| `linux_amd64` classifier jar | 476KB |
| `darwin_aarch64` classifier jar | 354KB |

The classifier jars are the official ones on Maven Central: the classes plus one native library.
A player downloads one of them once, and again only when the zstd version changes.

## 3. Facts the plan rests on

Checked in the local sources (Forge `fmlloader` 1.20.1-47.4.20, NeoForge `loader` 4.0.44) or in
this repository:

- **The client core mod already does not bundle zstd-jni.**
  `client/mc/1.21.1-neoforge/build.gradle` and `client/mc/1.20.1-forge/build.gradle` declare it
  `implementation` without jarjar, so the core jar needs no change.
- **A plain jar in `mods` is rejected by both loaders.** Forge 47
  (`AbstractModProvider.createMod`) and NeoForge (`JarModsDotTomlModFileReader.createModFile`)
  accept a jar without `mods.toml` only when its manifest has `FMLModType`. The library jar needs
  `FMLModType: GAMELIBRARY`.
- **Libraries are de-duplicated by module name.** Forge 47 `UniqueModListBuilder` groups files
  without mods by `getSecureJar().name()` and keeps the highest `Implementation-Version`.
  NeoForge has a class of the same name and shape; it was not read line by line.
- **The official manifest has `Implementation-Version` but no `Automatic-Module-Name`**, so the
  module name is derived from the file name. Our jar must resolve to the same module name as a
  jarjar'd `zstd-jni-<version>.jar` in another mod, or the two become different modules that
  export the same package. Expected name: `zstd.jni`. Not verified; step 0 checks it.
- **Thinning only removes zstd-jni that is declared through jarjar.** The shaded-class rule in
  `src/play/thin.rs` (`shaded`) covers Kotlin packages only.
- **A class path copy plus a module copy is a JPMS name clash**
  (`client/mclaunch/.../GameKotlinRuntime.kt`, the comment on `com.github.luben:zstd-jni`).
- **Compose and Slint share the `mods` folder**, and Compose mounts zstd on the class path
  (`MinecraftLauncher.kt`, `RdiRuntimeSelection`).
- **`src/play/mods_sync.rs` leaves unknown jars in `mods` alone**, so the library jar needs no
  exemption there.
- **The server core mods already jarjar the `linux_amd64` classifier jar**
  (`server/mc/1.20.1-forge/build.gradle`, `server/mc/1.21.1-neoforge/build.gradle`). Rooms run
  that way today; the server side is not part of this plan.

Not checked:

- How Fabric and Forge 1.7.10 treat a non-mod jar in `mods`. The jar may need a
  `fabric.mod.json`.
- Whether a mod that copies zstd classes into its own jar without renaming the package exists in
  real rooms. It would clash with the library jar. Thinning does not handle that case today
  either.

## 4. Steps

### Step 0: manual check, no production code

1. Take the official `win_amd64` jar, add the manifest attributes by hand, put it in `mods`.
2. Start 1.20.1 Forge and 1.21.1 NeoForge without zstd on the class path and join a room.
3. Add a mod that bundles zstd-jni through jarjar and start again. FML must keep one copy and
   the game must start.

If this fails, stop and discuss the approach again with the owner.

### Step 1: packaging

- A small Gradle project (proposed: `client/mc/zstd-lib`) with one task that writes three files:
  `rdi-zstd-jni-1.5.7-23-win_amd64.jar`, `...-linux_amd64.jar`, `...-darwin_aarch64.jar`.
- Each is the official classifier jar unchanged, plus `FMLModType: GAMELIBRARY` and
  `Automatic-Module-Name` in the manifest.
- Version 1.5.7-23: games already run it, because the class path copy comes from the launcher's
  own dependency (`client/ui/gradle/libs.versions.toml`). The mods compile against 1.5.7-11.

The platform is part of the file name on purpose. A game folder copied to another system then
lacks the right file, and the launcher downloads it instead of loading the wrong native library.

### Step 2: master

- `GET /update/mc-lib/zstd/{platform}` returns the file name and SHA-1.
- `GET /update/mc-lib/zstd/{platform}/file` returns the file.
- The files live in `CLIENT_LIBS_DIR`, published beside the core jars. A missing file is a clear
  request error.
- One focused unit test: platform validation and the missing file.

### Step 3: Slint launcher

- Turn `prepare` in `src/play/core.rs` into a general "sync one fixed file into `mods`" and call
  it twice: core mod, then the zstd library. The platform comes from the build target.
- After the sync, remove other `rdi-zstd-jni-*.jar` files from `mods` (older versions, other
  platforms).
- Drop `zstd` from the `game-runtime` manifest (schema 2). Change `GameRuntimeExport.kt` and
  `src/play/runtime.rs` together and update the fixtures (`protocol/fixtures/j5b-launch.json`).

### Step 4: Compose launcher

Only if Compose still ships when this plan runs. See D1.

### Step 5: validation and release

- Rust tests, `GameRuntimeExportTest`, the new master test.
- Live: join a real room on 1.20.1 Forge and on 1.21.1 NeoForge.
- If Compose still ships: start the same modpack from Slint and from Compose in turn.
- Release order: master first (routes and the three files), then the launcher.

## 5. Open decisions

Recommendations as given on 2026-11-23. The owner has not answered them.

- **D1, Compose.** Recommended: Compose deletes `rdi-zstd-jni-*.jar` from `mods` before it starts
  a game and keeps its class path entry. Slint puts the file back from the cache through a hard
  link at its next start, without a download. The alternative, moving Compose to the library jar
  as well, is much more work for a launcher that is being retired.
  **The owner's deferral may settle this**: if the plan runs after Slint has replaced Compose,
  step 4 and this decision are not needed. Confirm when the plan is picked up.
- **D2, scope.** Recommended: 1.20.1 Forge and 1.21.1 NeoForge only. Fabric and 1.7.10 (GTNH)
  follow once the non-mod jar behaviour is checked. Starting them from Rust belongs to J5c; if
  J5c is done by the time this plan runs, include them.
- **D3, who names the zstd version.** Recommended: the server returns the file name and SHA-1,
  so a zstd upgrade needs no launcher release.
- **D4, the thinning step for zstd-jni.** Recommended: leave it alone in this plan. With the
  library jar present, what it removes is supplied by the library jar, so it does no harm, and
  changing it would make the thinning cache that Slint and Compose share inconsistent. Delete it
  together with the rest of thinning when the Kotlin class path mount goes away (owner direction
  of 2026-11-23 in `J5B-PLAN.md`); the small zstd step then no longer needs to be kept.

## 6. Options that were considered and not chosen

- **jarjar a three-platform jar (about 1.1MB) into the core mod.** No launcher change, but every
  core update carries the extra 1.1MB.
- **One library jar with all three platforms.** Also a one-time download, about twice the size,
  and it needs a merge step in packaging.
- **A pure-Java zstd implementation.** Not checked library by library. The core mod uses a
  compression context that persists across packets (`ZstdCompressCtx` with `EndDirective`),
  which pure-Java implementations are not expected to support.
