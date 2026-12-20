//! Re-evaluate ownership with the current launcher, never trust a classification from disk.
use super::{FANCYMENU_OPTIONS, option_overrides};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    OfficialImmutableBinary,
    PersonalPreference,
    WorldDirectory,
    UserExplorationDir,
    OfficialManagedConfig,
    UserData,
}

/// None means excluded from migration. Exclusions must never drop files shipped by the author.
pub fn classify(path: &str, official: bool) -> Option<Ownership> {
    use Ownership::*;
    let lower = path.to_lowercase();
    let p = lower.as_str();
    let (root, rest) = p.split_once('/').unwrap_or((p, ""));
    if root == ".rdi" {
        return (!official && rest.starts_with("update-backups/")).then_some(UserData);
    }
    if root == "saves" {
        return Some(WorldDirectory);
    }
    if matches!(
        root,
        "xaero" | "xaerowaypoints" | "xaeroworldmap" | "journeymap" | "voxelmap"
    ) {
        return Some(UserExplorationDir);
    }
    if !official
        && (matches!(
            root,
            "logs"
                | "crash-reports"
                | ".mixin.out"
                | "dynamic-data-pack-cache"
                | "tacz_backup"
                | "natives"
                | "webcache"
                | "jcef"
                | "rdi-save-import-staging"
        ) || p.ends_with(".log")
            || p.ends_with(".log.gz")
            || p.starts_with("mods/x$_")
            || (p.starts_with("mods/rdi-5-mc-client-") && p.ends_with(".jar")))
    {
        return None;
    }
    if official
        && !rest.contains('/')
        && ((root == "mods" && rest.ends_with(".jar"))
            || (matches!(root, "resourcepacks" | "shaderpacks") && rest.ends_with(".zip")))
    {
        return Some(OfficialImmutableBinary);
    }
    let config_name = rest.split(['/', '.', '-', '_']).next().unwrap_or_default();
    if matches!(
        p,
        "options.txt" | "optionsof.txt" | "optionsshaders.txt" | "servers.dat" | "servers.dat_old"
    ) || (root == "shaderpacks" && rest.ends_with(".zip.txt"))
        || (root == "config"
            && matches!(
                config_name,
                "jei"
                    | "emi"
                    | "embeddium"
                    | "sodium"
                    | "rubidium"
                    | "iris"
                    | "oculus"
                    | "xaero"
                    | "xaerominimap"
                    | "xaeroworldmap"
            ))
    {
        return Some(PersonalPreference);
    }
    Some(if official {
        OfficialManagedConfig
    } else {
        UserData
    })
}

/// Return None for ordinary files, whose verification depends on ownership and merge decisions.
pub fn verify_generated(path: &str, bytes: &[u8], mc_version: &str) -> Option<bool> {
    match path {
        "config/fancymenu/options.txt" => Some(bytes == FANCYMENU_OPTIONS),
        "options.txt" => Some(std::str::from_utf8(bytes).is_ok_and(|text| {
            option_overrides(mc_version).iter().all(|&(key, expected)| {
                let mut values = text
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .filter_map(|(k, v)| (k == key).then_some(v));
                values.next() == Some(expected) && values.all(|v| v == expected)
            })
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack_install::{archive, merge_options};

    #[test]
    fn ownership_and_generated_files() {
        use Ownership::*;
        for (path, expected) in [
            ("mods/Foo.JAR", OfficialImmutableBinary),
            ("shaderpacks/a.zip", OfficialImmutableBinary),
            ("shaderpacks/a.zip.txt", PersonalPreference),
            ("config/jei/abc.ini", PersonalPreference),
            ("saves/世界/level.dat", WorldDirectory),
            ("XaeroWaypoints/a", UserExplorationDir),
            ("kubejs/foo.js", OfficialManagedConfig),
            ("tacz_backup/a.zip", OfficialManagedConfig),
            (
                "config/ponderer/logs/last_web_content.log",
                OfficialManagedConfig,
            ),
        ] {
            assert_eq!(classify(path, true), Some(expected));
        }
        assert_eq!(classify("tacz_backup/a.zip", false), None);
        assert_eq!(
            classify(".rdi/update-backups/old/file", false),
            Some(UserData)
        );
        for mc in ["V071", "V201"] {
            let options = merge_options("lang:en_us\nfov:0.3", &option_overrides(mc));
            assert_eq!(
                verify_generated("options.txt", options.as_bytes(), mc),
                Some(true)
            );
            assert_eq!(
                verify_generated("options.txt", format!("{options}\nlang:bad").as_bytes(), mc),
                Some(false)
            );
            assert_eq!(
                verify_generated("config/fancymenu/options.txt", b"old", mc),
                Some(false)
            );
        }
    }

    #[test]
    #[ignore = "requires the 43 local historical client archives"]
    fn historical_client_archives() -> anyhow::Result<()> {
        let mut counts = [0; 4];
        for pack in std::fs::read_dir("../../server/master/run/modpack")? {
            let pack = pack?.path();
            if !pack.is_dir() {
                continue;
            }
            for file in std::fs::read_dir(pack)? {
                let file = file?.path();
                let name = file.to_string_lossy();
                if !(name.ends_with("-client.zip") || name.ends_with("-client.tar.zst")) {
                    continue;
                }
                let mut options = false;
                let mut menu = false;
                let mut originals = Vec::new();
                archive::for_each(
                    &file,
                    archive::MODPACK_LIMITS,
                    &Default::default(),
                    &mut |entry, input| {
                        let path = entry.path.as_str();
                        if !entry.directory
                            && matches!(path, "options.txt" | "config/fancymenu/options.txt")
                        {
                            let mut bytes = vec![];
                            input.read_to_end(&mut bytes)?;
                            let generated = if path == "options.txt" {
                                let merged = merge_options(
                                    std::str::from_utf8(&bytes)?,
                                    &option_overrides("V201"),
                                )
                                .into_bytes();
                                options = bytes != merged;
                                merged
                            } else {
                                menu = bytes != FANCYMENU_OPTIONS;
                                FANCYMENU_OPTIONS.to_vec()
                            };
                            assert_eq!(
                                verify_generated(path, &generated, "V201"),
                                Some(true),
                                "{name}"
                            );
                            originals.push((path.to_owned(), bytes));
                        }
                        Ok(())
                    },
                )?;
                super::super::tests::install_and_repair_settings(&originals)?;
                counts[0] += 1;
                counts[1] += i32::from(options);
                counts[2] += i32::from(menu);
                counts[3] += i32::from(options || menu);
            }
        }
        assert_eq!(counts, [43, 23, 16, 32]);
        Ok(())
    }
}
