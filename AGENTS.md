# RDI5

Players upload Minecraft modpacks, create a host and invite friends to play.

- Use player terminology. Prefer `host` over `Docker container`. Hide orchestration and deployment details unless specifically needed.
- In English identifiers, docs and chat, use **host** for 房间. Leave existing `room` module names unchanged unless asked.

## Product design principle

**凡是AI擅长的认知工作，都尽可能交给Agent。RDI集中做好AI需要调用的确定性工具。**

When designing or reviewing a feature, first consider whether an agent can meet the player's need with existing tools or a small extension.

- Let agents interpret player intent, explain trade-offs, recommend options and plan next steps.
- Keep data retrieval, validation, permission checks and execution in RDI. Expose reusable tools that return verifiable results or explicit failures.
- For example, an agent recommends mods for a play style. RDI checks available versions and dependencies, runs tests and reports the results.

## Workflow

Write all Git commit messages in English, including the subject and body.

Before making code changes, explain the proposed changes and provide a concrete implementation plan.

Execute and validate within the approved scope. Revisit the plan only when new evidence requires a material change.

Production changes on rdi6 require the owner's explicit approval. Test operations that change data (modpacks, hosts, accounts) against a local master, never against production.

Use only the restricted `rdi-deploy` SSH account for release operations on rdi6, including transfer, staging, verification and rollback. Never use personal SSH accounts or SMB for releases, even as a fallback. Check legacy release tools for SMB defaults before running them.

## Module instructions

Read the applicable `AGENTS.md` files along the path to the code you work on.
Check these instructions even when starting a task from the repository root.

- For launcher work, including UI testing and releases, read [client/launcher/AGENTS.md](client/launcher/AGENTS.md).
- For Master work, read [server/master/AGENTS.md](server/master/AGENTS.md).
  Any server-side Modpack logic change requires the `modpackServiceTest` procedure there,
  even when the changed file lives outside Master.
- For Forge 1.20.1 host work, read [server/mc/1.20.1-forge/AGENTS.md](server/mc/1.20.1-forge/AGENTS.md).

## Repository map

| Path | Purpose |
| --- | --- |
| `client/launcher/` | Rust + Slint launcher. Add new launcher features here. |
| `client/installer/` | Rust `rdi-installer.exe` embeds the launcher for fresh installs. |
| `client/launcher/crates/rdi-release/` | Run `cargo run --locked -p rdi-release -- runtime` from `client/launcher/` after building the platform media JAR. |
| `client/` | Use its wrapper for shared Kotlin libraries, media tests and the player database. See `client/README.md` for tasks and archive recovery. |
| `client/mc/`, `server/mc/` | Client and host mods. Each version/loader directory has its own `gradlew.bat`. |
| `common/` | Shared models, DTOs, networking, parsers, utilities and Rust crates (`anvilrw-rs`, `session-resume-rs`). |
| `server/master/` | Ktor backend, host orchestration, MongoDB and PostgreSQL (Exposed + Flyway). |
| `server/proxy-rs/` | Rust game proxy. Build and test here with Cargo. Leave obsolete `server/proxy2` alone unless asked. |
| `server/dm-master/`, `server/dm-gateway/` | Rust Distributed Multiplayer services. Players host from their game and others join through the gateway. See each README. |

Update shared DTOs and models in `common/` first, then update client and server callers.

The shared version catalog is `client/gradle/libs.versions.toml`.
The launcher embeds `client/launcher/assets/mod_slug_map.tsv.zst`. Refresh the CurseForge and Modrinth slug mapping offline as described in [the conversion guide](client/launcher/tools/mod_slug_map.md).

## Build and test

- Run Cargo from the crate directory and Gradle from the module directory. There is no root Gradle wrapper.
- In WSL, run Gradle through Windows `pwsh.exe` using the module's `gradlew.bat`.
- Inspect the Windows host Gradle cache. Do not rely on WSL's `~/.gradle` for project dependencies.
- Write Kotlin tests in `*Test.kt` using Kotlin Test on the JUnit Platform.

### Minecraft sources

Mod directories include `1.7.10-forge`, `1.20.1-forge`, `1.20.1-fabric` and `1.21.1-neoforge`.
Prefer checking local sources when behavior depends on Minecraft or loader internals.

- NeoForge 1.21.1 — `client/mc/1.21.1-neoforge/build/moddev/artifacts/neoforge-${neoforge-version}-sources`
- Forge 1.20.1 — `client/mc/1.20.1-forge/build/moddev/artifacts/forge-1.20.1-${forge-version}-sources`

## Code and text conventions

- Use UUIDv7 for new model identifiers requiring UUIDs. Use UUIDv4 only for a specific compatibility requirement.
- Use LF for text files except `*.bat` and `*.cmd`, which use CRLF per `.gitattributes`.
  Do not commit line-ending-only changes.
- In Chinese text, including UI copy, omit spaces between Chinese characters and numbers or Latin letters
  (`Mod数量8个`) unless syntax or readability requires them.

### Kotlin

- Use UTF-8, four-space indentation and standard Kotlin naming.
- Use UpperCamelCase for enum entries (`ContentPlatform.CurseForge`).
- Use `calebxzau.*` only for new packages. Preserve existing package names, including `calebxzhou.*`,
  when adding or editing classes. Do not migrate existing packages.
- Brace template variables touching surrounding text (`"测试${abc}测试"`).
  Simple, unambiguous variables separated by whitespace may remain unbraced.

### Kotlin error handling

- Expose expected failures explicitly. Prefer `Result<T>` over silent nulls for disk or network I/O,
  parsing, external processes, remote APIs and other fallible operations.
- Handle failures explicitly at the call site or propagate with `getOrThrow()`.
- Normally log the exception with its stack trace or propagate it to the responsible caller.
- Avoid `getOrNull()` for observable failures. Never silently swallow meaningful failures.
