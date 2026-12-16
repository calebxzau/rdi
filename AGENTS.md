## Project Overview

This project is a Minecraft multiplayer hosting system.

Users can upload Minecraft modpacks, create a host, and invite friends to play together.

When designing user-facing features, prefer Minecraft/player terminology over infrastructure terminology. Hide unnecessary implementation details from users whenever possible.

For example:
- Prefer `host`（房间） over `Docker container`.
- Do not expose backend orchestration or deployment details unless the user specifically needs them.
- User-facing text should describe what the feature means to a Minecraft player rather than how the backend implements it.

In English (identifiers, docs, chat), 房间 is **host**, not "room". Do not rename existing `room` modules unless asked.

---

## 1. Agent Workflow

Write all Git commit messages in English, including the subject and body.

Before making code changes, explain the proposed changes and provide a concrete implementation plan.

Execute and validate within the approved scope; revisit the plan only when new evidence requires a material change.

Production changes on rdi6 require the owner's explicit approval. Test operations that change data (modpacks, hosts, accounts) against a local master, never against production.

Use only the restricted `rdi-deploy` SSH account for release operations on rdi6, including transfer, staging, verification and rollback. Never use personal SSH accounts or SMB for releases, even as a fallback. Check legacy release tools for SMB defaults before running them.

---

## 2. Project Structure

There is no root `gradlew` for the entire repository. Run Gradle from the module's own directory (see section 9), and Cargo from the crate's own directory.

Some modules have their own `AGENTS.md` (for example `client/ui/`, `client/bg-renderer/`, `server/mc/1.20.1-forge/`). Read it when working there.

### `client/launcher/`

The Rust + Slint launcher, crate `rdi-launcher`. Windows players run it as `start.exe` since 2026-12-09. New launcher features go here.
Build and test with Cargo from this directory (Windows toolchain, through `pwsh.exe`).
Releases use the WSL entry `client/launcher/release.sh` (forwards to Python 3.11+ `release.py`, `prepare`, `publish`, `rollback`, `cleanup`, backed by Windows native `rdi-release.exe`); follow `client/launcher/N3-RUNBOOK.md` (historical 2026-12-09 switch record lives in `client/launcher/J6-PLAN.md`). Production operations require explicit owner approval.

### `client/ui/`

The Compose launcher. Windows players moved to `client/launcher/` on 2026-12-09; macOS and Linux players still run it. No new features. The owner decides what happens to the code: archive, never delete.

`:ui-service:gameRuntime` still builds the game runtime jars that the Slint launcher ships.

UI assets and icons are located under:

```text
client/ui/assets/src/main/resources/assets
```

### `client/installer/`

Rust `rdi-installer.exe` for fresh installs. It embeds the launcher package.

### `client/mc/` and `server/mc/`

The RDI mods per Minecraft version and loader (`1.7.10-forge`, `1.20.1-forge`, `1.20.1-fabric`, `1.21.1-neoforge`): the client side in `client/mc/`, the host side in `server/mc/`. Each version folder has its own `gradlew.bat`.

### `common/`

Shared code used by multiple modules.

Contains:

* Shared models
* DTOs
* Network helpers
* Parsing services
* Shared utilities

Rust crates shared by several programs live here too (`anvilrw-rs`, `session-resume-rs`).

When changing a shared DTO or model:

1. Update `common` first.
2. Then update client/server callers.

### `server/master/`

Main backend.

Technologies include:

* Ktor
* MongoDB and PostgreSQL (Exposed + Flyway)
* Host orchestration

### `server/proxy-rs/`

Rust game proxy service. Build and test with Cargo from this directory.

`server/proxy2` is obsolete, replaced by `proxy-rs`. Leave it alone unless asked.

### `server/dm-master/` and `server/dm-gateway/`

Rust services for DM (Distributed Multiplayer): a player hosts from their own game and others join through the gateway. See their `README.md`.

---

## 3. UI Guidelines

### Slint launcher (`client/launcher/ui`)

* For icon-based actions, consider `CircleIconButton` (`ui/components/glass_button.slint`) before introducing another button style.
* Hover hints use `hint: "...";` (drawn by `HintLayer`), never Slint's `Tooltip`: its delay cannot be shortened.
* Paged lists load the next page on scroll with `AutoLoad` (`ui/components/auto_load.slint`). No 加载更多 button; a retry button appears only after a failed page.
* Times in lists use `crate::human_time::relative_now` (昨天14:37, 3天前), phrased `{time}安装` / `{time}上传`. Detail views keep exact times.
* Test the UI through the `slint-ui` MCP with `cargo preview-run` or `cargo preview-ship` (aliases in `client/launcher/.cargo/config.toml`), not with native mouse and keyboard scripts.
* Launcher MCP tool names are `[namespace_]resource_action` in snake_case, verb last (`modpack_version_mod_add`).
* Check macOS and Linux builds with `cargo-zigbuild` locally; anything it cannot build goes to GitHub Actions.

### Compose launcher (`client/ui/`)

* Always use Material 3. Do not introduce or use Material 2 components.
* Prefer `CircleIconButton` for icon-based actions.
* Names: screens `*Screen.kt`, reusable cards `*Card.kt`, reusable buttons `*Button.kt`; other reusable components follow the same descriptive style.

---

## 4. Kotlin Style and Naming

Use UTF-8, 4-space indentation and the standard Kotlin naming conventions.

Enum entries use `UpperCamelCase` (`ContentPlatform.CurseForge`), not `UPPER_SNAKE_CASE`.

### Package Names

Only newly created packages should use the prefix:

```text
calebxzau.*
```

When adding or modifying a class in an existing package, preserve that package's
name, including existing `calebxzhou.*` packages. Do not migrate existing packages
as part of this rule.

### String Templates

When a Kotlin string template variable directly touches surrounding text, always use braces.

Prefer:

```kotlin
"测试${abc}测试测试"
```

Do not write:

```kotlin
"测试$abc测试测试"
```

Simple unambiguous templates separated by whitespace may remain unbraced.

---

## 5. UUIDs

When introducing a model that requires a UUID, use UUIDv7.

Do not introduce UUIDv4 for new model identifiers unless there is a specific compatibility requirement.

---

## 6. Fallible Kotlin Operations

Functions that can reasonably fail should normally expose that failure explicitly.

Examples include:

* Disk I/O
* Network I/O
* File parsing
* External process execution
* Remote API calls
* Other operations with expected runtime failure modes

Prefer:

```kotlin
fun loadSomething(): Result<Something>
```

over silently returning `null` for failures.

### Handling `Result`

At the call site, prefer explicit handling such as:

```kotlin
runCatching {
    ...
}.getOrElse { exception ->
    logger.error("Failed to ...", exception)
    ...
}
```

or:

```kotlin
result.getOrThrow()
```

when propagation is appropriate.

Reduce the use of:

```kotlin
getOrNull()
```

for failures that should be observable.

Exceptions should normally be:

* Explicitly logged with the exception attached, or
* Propagated/thrown when the caller is responsible for handling them.

Do not silently swallow meaningful failures.

---

## 7. Line Endings

All text files use LF, except `*.bat` and `*.cmd`, which use CRLF.
The root `.gitattributes` enforces this. Do not commit line-ending-only changes.

---

## 8. Chinese Text Formatting

Do not add unnecessary spaces between Chinese characters and numbers or Latin letters.

Prefer:

```text
Mod数量8个
```

Do not write:

```text
Mod 数量 8 个
```

Follow the same convention for user-facing Chinese text unless spacing is required for readability or syntax.

---

## 9. WSL and Windows

When running inside WSL:

### Gradle Cache

If Gradle cache contents need to be inspected, use the Windows host Gradle cache.

Do not inspect the WSL `~/.gradle` cache as the authoritative project cache.

### Running Gradle

Run Gradle through Windows `pwsh.exe` and the module-local `gradlew.bat`.

---

## 10. Minecraft Source Code References

Minecraft/loader source code is available locally and may be inspected when implementation behavior needs to be verified.

### Minecraft 1.21.1 + NeoForge

Source location:

```text
client/mc/1.21.1-neoforge/build/moddev/artifacts/neoforge-${neoforge-version}-sources
```

### Minecraft 1.20.1 + Forge

Source location:

```text
client/mc/1.20.1-forge/build/moddev/artifacts/forge-1.20.1-${forge-version}-sources
```

Prefer consulting these sources when behavior depends on Minecraft, Forge, or NeoForge internals rather than guessing their implementation.

---

## 11. Testing

Kotlin tests use Kotlin Test on the JUnit Platform, in files named `*Test.kt`.

### Modpack Changes

Whenever an agent changes Modpack server-side logic, run the focused
`modpackServiceTest` task from `server/master` through Windows `pwsh.exe` and the
module-local wrapper:

```powershell
.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin
```

If the task cannot run, report the exact blocker and do not claim that
ModpackService validation passed.
