use super::*;
use crate::catalog::{
    DependencyRequirement,
    lookup::Position,
    transport::{Transport, TransportFuture},
};
use reqwest::Method;
use serde_json::json;
use std::{sync::Arc, time::Duration};

struct Fake<F>(F);

impl<F> Transport for Fake<F>
where
    F: Fn(Platform, Method, &str, Vec<(String, String)>, Option<Value>) -> anyhow::Result<Value>
        + Send
        + Sync,
{
    fn request<'a>(
        &'a self,
        platform: Platform,
        method: Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        Box::pin(async move { (self.0)(platform, method, path, query, body) })
    }
}

fn lookup(
    handler: impl Fn(
        Platform,
        Method,
        &str,
        Vec<(String, String)>,
        Option<Value>,
    ) -> anyhow::Result<Value>
    + Send
    + Sync
    + 'static,
) -> Lookup {
    Lookup::new(Arc::new(Fake(handler)))
}

fn provider(lookup: &Lookup) -> PlatformProvider<'_> {
    PlatformProvider::new(lookup, Instant::now() + Duration::from_secs(5))
}

fn target() -> Target {
    Target {
        minecraft: "1.21.1".into(),
        loader: "neoforge".into(),
    }
}

fn project(platform: Platform, id: &str) -> ProjectRef {
    ProjectRef {
        platform,
        id: id.into(),
    }
}

fn file(platform: Platform, id: &str) -> FileRef {
    FileRef {
        platform,
        id: id.into(),
    }
}

fn mr_project(kind: &str) -> Value {
    json!({"id":"project","slug":"dep-test-project","title":"Test mod","project_type":kind})
}

fn mr_file(id: &str, version: &str, channel: &str, date: &str) -> Value {
    json!({
        "id":id,"project_id":"project","version_number":version,
        "version_type":channel,"date_published":date,
        "game_versions":["1.21.1"],"loaders":["neoforge"],"dependencies":[],
        "files":[{"filename":"test.jar","primary":true,"url":"https://cdn.modrinth.com/test.jar",
            "hashes":{"sha1":"a9993e364706816aba3e25717850c26c9cd0d89d"},"size":123}]
    })
}

fn cf_project() -> Value {
    json!({"data":{"id":42,"gameId":432,"classId":6,"slug":"test-mod",
        "name":"Test mod","allowModDistribution":false}})
}

fn cf_file(id: u64, channel: u64, date: &str) -> Value {
    json!({
        "id":id,"modId":42,"gameId":432,"releaseType":channel,"fileDate":date,
        "gameVersions":["1.21.1","NeoForge"],"dependencies":[],
        "fileName":"test.jar","downloadUrl":null,"fileFingerprint":123
    })
}

#[tokio::test]
async fn select_prefers_newest_exact_release_over_beta_and_alpha_and_reuses_list() {
    let queries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = queries.clone();
    let lookup = lookup(move |platform, method, path, query, _| {
        assert_eq!((platform, method), (Platform::Modrinth, Method::GET));
        match path {
            "project/project" => Ok(mr_project("mod")),
            "project/project/version" => {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert!(query.contains(&("game_versions".into(), "[\"1.21.1\"]".into())));
                assert!(query.contains(&("loaders".into(), "[\"neoforge\"]".into())));
                let mut adjacent = mr_file("adjacent", "5", "release", "2026-07-01T00:00:00Z");
                adjacent["game_versions"] = json!(["1.21"]);
                let mut wrong_loader = mr_file("forge", "6", "release", "2026-07-01T00:00:00Z");
                wrong_loader["loaders"] = json!(["forge"]);
                Ok(json!([
                    mr_file("old", "1", "release", "2026-05-01T13:00:00+02:00"),
                    mr_file("beta", "3", "beta", "2026-06-01T00:00:00Z"),
                    adjacent,
                    wrong_loader,
                    mr_file("alpha", "4", "alpha", "2026-06-03T00:00:00Z"),
                    mr_file("new", "2", "release", "2026-05-01T12:00:00Z"),
                ]))
            }
            _ => panic!("unexpected request {path}"),
        }
    });
    let project = project(Platform::Modrinth, "project");
    let filtered = lookup
        .files(
            &project,
            &Filters {
                minecraft: Some("1.21.1".into()),
                loader: Some("neoforge".into()),
                ..Default::default()
            },
            Position::default(),
            1,
            Instant::now() + Duration::from_secs(1),
        )
        .await;
    assert_eq!(filtered.rows[0]["file_id"], "alpha");
    let release = provider(&lookup)
        .select_file(&project, &target())
        .await
        .unwrap();
    assert_eq!(release.file.reference.id, "new");
    assert!(!release.incomplete);
    assert_eq!(release.file.digests.len(), 1);
    assert_eq!(release.file.digests[0].algorithm, Algorithm::Sha1);
    assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pages_curseforge_to_find_newest_beta_after_seen_alpha() {
    let lookup = lookup(|platform, method, path, query, _| {
        assert_eq!((platform, method), (Platform::CurseForge, Method::GET));
        match path {
            "mods/42" => Ok(cf_project()),
            "mods/42/files" => {
                assert!(query.contains(&("gameVersion".into(), "1.21.1".into())));
                assert!(query.contains(&("modLoaderType".into(), "6".into())));
                if query.contains(&("index".into(), "0".into())) {
                    Ok(
                        json!({"data":[cf_file(101, 3, "2026-04-04T00:00:00Z"), cf_file(102, 2, "2026-04-01T00:00:00Z")],
                        "pagination":{"index":0,"totalCount":3}}),
                    )
                } else {
                    assert!(query.contains(&("index".into(), "2".into())));
                    Ok(json!({"data":[cf_file(103, 2, "2026-04-02T00:00:00Z")],
                        "pagination":{"index":2,"totalCount":3}}))
                }
            }
            _ => panic!("unexpected request {path}"),
        }
    });
    let release = provider(&lookup)
        .select_file(&project(Platform::CurseForge, "42"), &target())
        .await
        .unwrap();
    assert_eq!(release.file.reference.id, "103");
    assert_eq!(release.file.channel, Channel::Beta);
    assert!(release.distribution_restricted);
    assert!(!release.incomplete);
}

#[tokio::test]
async fn releases_only_expose_confirmed_counterparts_without_changing_file_identity() {
    let cf = Platform::CurseForge;
    let mr = Platform::Modrinth;
    for (platform, slug, expected) in [
        (cf, "CREATE", Some("create")),
        (mr, "create", Some("create")),
        (cf, "create-fabric", Some("create-fabric")),
        (mr, "create-fabric", Some("create-fabric")),
        (cf, "applied-energistics-2", Some("ae2")),
        (mr, "ae2", Some("applied-energistics-2")),
        (cf, "chalk", Some("chalk-mod")),
        (mr, "chalk", Some("chalk-fabric")),
        (cf, "advanced-machines", None),
        (mr, "advanced-machines-uuum", None),
        (mr, "no-offline-dependency-mapping-test", None),
    ] {
        let lookup = lookup(move |source, _, path, _, _| {
            assert_eq!(source, platform);
            match path {
                "mods/42" => {
                    let mut raw = cf_project();
                    raw["data"]["slug"] = json!(slug);
                    Ok(raw)
                }
                "mods/42/files" => Ok(json!({
                    "data": [cf_file(101, 1, "2026-04-04T00:00:00Z")],
                    "pagination": {"index": 0, "totalCount": 1}
                })),
                "project/project" => {
                    let mut raw = mr_project("mod");
                    raw["slug"] = json!(slug);
                    Ok(raw)
                }
                "project/project/version" => Ok(json!([
                    mr_file("native", "1", "release", "2026-04-04T00:00:00Z"),
                ])),
                _ => panic!("unexpected request {path}"),
            }
        });
        let project = project(platform, if platform == cf { "42" } else { "project" });
        let release = provider(&lookup).select_file(&project, &target()).await.unwrap();
        assert_eq!(release.file.project, project);
        assert_eq!(release.file.reference, file(platform, if platform == cf { "101" } else { "native" }));
        assert_eq!(release.slug, slug);
        assert_eq!(release.counterpart_slug.as_deref(), expected, "{platform:?} {slug}");
    }
}

#[tokio::test]
async fn alpha_only_returns_two_newest_candidates_without_selecting() {
    let lookup = lookup(|_, _, path, _, _| match path {
        "project/project" => Ok(mr_project("mod")),
        "project/project/version" => Ok(json!([
            mr_file("earliest", "1", "alpha", "2026-01-01T00:00:00Z"),
            mr_file("last", "3", "alpha", "2026-03-01T00:00:00Z"),
            mr_file("next", "2", "alpha", "2026-02-01T00:00:00Z"),
        ])),
        _ => panic!("unexpected request {path}"),
    });
    let failure = provider(&lookup)
        .select_file(&project(Platform::Modrinth, "project"), &target())
        .await
        .unwrap_err();
    assert_eq!(failure.code, "alpha_only");
    assert_eq!(failure.candidates.len(), 2);
    assert_eq!(failure.candidates[0].file.id, "last");
    assert_eq!(failure.candidates[1].file.id, "next");
}

#[tokio::test]
async fn curseforge_exact_file_parses_each_relation_and_keeps_good_evidence() {
    let lookup = lookup(|platform, method, path, _, body| match path {
        "mods/42" => Ok(cf_project()),
        "mods/files" => {
            assert_eq!((platform, method), (Platform::CurseForge, Method::POST));
            assert_eq!(body, Some(json!({"fileIds":[101]})));
            let mut raw = cf_file(101, 3, "2026-04-04T00:00:00Z");
            raw["hashes"] = json!([{"algo":1,"value":"a9993e364706816aba3e25717850c26c9cd0d89d"}]);
            raw["dependencies"] = json!([
                {"modId":51,"relationType":1},
                {"modId":52,"relationType":2},
                {"modId":53,"relationType":3,"fileId":303},
                {"modId":54,"relationType":4},
                {"modId":55,"relationType":5},
                {"modId":56,"relationType":6,"fileId":0},
                {"modId":57,"relationType":900},
                {"modId":"../mods","relationType":3},
            ]);
            Ok(json!({"data":[raw]}))
        }
        _ => panic!("unexpected request {path}"),
    });
    let release = provider(&lookup)
        .get_file(&file(Platform::CurseForge, "101"), &target())
        .await
        .unwrap();
    assert_eq!(release.file.channel, Channel::Alpha);
    assert_eq!(release.file.version.as_deref(), Some("test.jar"));
    assert_eq!(release.file.digests.len(), 1);
    assert_eq!(release.file.digests[0].algorithm, Algorithm::Sha1);
    assert!(release.incomplete);
    assert!(release.distribution_restricted);
    assert!(release.file.url.is_none());
    use DependencyRequirement::*;
    assert_eq!(
        release
            .file
            .dependencies
            .iter()
            .map(|d| d.requirement)
            .collect::<Vec<_>>(),
        [Embedded, Optional, Required, Tool, Incompatible, Included],
    );
    assert_eq!(
        release.file_dependency_owners[&file(Platform::CurseForge, "303")],
        project(Platform::CurseForge, "53"),
    );
    assert_eq!(
        release.file.dependencies[5].target,
        DependencyTarget::Project(project(Platform::CurseForge, "56")),
    );
}

#[tokio::test]
async fn modrinth_keeps_exact_owner_and_marks_external_and_conflicting_rows_incomplete() {
    let lookup = lookup(|_, _, path, query, _| match path {
        "project/project" => Ok(mr_project("mod")),
        "versions" => {
            assert_eq!(query, vec![("ids".into(), "[\"pinned\"]".into())]);
            let mut raw = mr_file("pinned", "1", "release", "2026-04-04T00:00:00Z");
            raw["dependencies"] = json!([
                {"version_id":"exact","project_id":"owner","dependency_type":"required"},
                {"version_id":"versionOnly","project_id":null,"dependency_type":"optional"},
                {"version_id":null,"project_id":"other","dependency_type":"incompatible"},
                {"file_name":"external.jar","dependency_type":"embedded"},
                {"version_id":"disputed","project_id":"one","dependency_type":"required"},
                {"version_id":"disputed","project_id":"two","dependency_type":"required"},
                {"version_id":"../bad","project_id":"safe","dependency_type":"required"},
            ]);
            Ok(json!([raw]))
        }
        _ => panic!("unexpected request {path}"),
    });
    let release = provider(&lookup)
        .get_file(&file(Platform::Modrinth, "pinned"), &target())
        .await
        .unwrap();
    assert!(release.incomplete);
    assert!(!release.distribution_restricted);
    assert_eq!(release.file.dependencies.len(), 3);
    assert_eq!(
        release.file.dependencies[0].target,
        DependencyTarget::File(file(Platform::Modrinth, "exact")),
    );
    assert_eq!(
        release.file_dependency_owners,
        BTreeMap::from([(
            file(Platform::Modrinth, "exact"),
            project(Platform::Modrinth, "owner")
        )]),
    );
}

#[tokio::test]
async fn verifies_remote_identity_and_distinguishes_wrong_target_from_missing_tags() {
    for (field, value, code) in [
        ("id", json!("wrong"), "identity_mismatch"),
        ("project_id", json!("../bad"), "incomplete_metadata"),
        ("loaders", json!([]), "incomplete_metadata"),
        ("game_versions", json!(["1.21"]), "target_mismatch"),
        ("loaders", json!(["forge"]), "target_mismatch"),
    ] {
        let lookup = lookup(move |_, _, path, _, _| {
            assert_eq!(path, "versions");
            let mut raw = mr_file("pinned", "1", "release", "2026-04-04T00:00:00Z");
            raw[field] = value.clone();
            Ok(json!([raw]))
        });
        assert_eq!(
            provider(&lookup)
                .get_file(&file(Platform::Modrinth, "pinned"), &target())
                .await
                .unwrap_err()
                .code,
            code,
        );
    }
    let lookup = lookup(|_, _, path, _, _| {
        assert_eq!(path, "project/project");
        Ok(mr_project("resourcepack"))
    });
    assert_eq!(
        provider(&lookup)
            .select_file(&project(Platform::Modrinth, "project"), &target())
            .await
            .unwrap_err()
            .code,
        "identity_mismatch",
    );
}

#[tokio::test]
async fn missing_dependencies_are_partial_and_exact_misses_do_not_try_other_versions() {
    let lookup = lookup(|_, _, path, _, _| match path {
        "project/project" => Ok(mr_project("mod")),
        "project/project/version" => {
            let mut raw = mr_file("adjacent", "1", "release", "2026-04-04T00:00:00Z");
            raw["game_versions"] = json!(["1.21"]);
            Ok(json!([raw]))
        }
        "versions" => {
            let mut raw = mr_file("pinned", "1", "release", "2026-04-04T00:00:00Z");
            raw.as_object_mut().unwrap().remove("dependencies");
            Ok(json!([raw]))
        }
        _ => panic!("unexpected request {path}"),
    });
    let provider = provider(&lookup);
    assert_eq!(
        provider
            .select_file(&project(Platform::Modrinth, "project"), &target())
            .await
            .unwrap_err()
            .code,
        "no_matching_file",
    );
    let release = provider
        .get_file(&file(Platform::Modrinth, "pinned"), &target())
        .await
        .unwrap();
    assert!(release.incomplete);
    assert!(release.file.dependencies.is_empty());
}

#[tokio::test]
async fn preserves_retry_after_and_stops_before_request_with_bad_id_or_expired_deadline() {
    let lookup = lookup(|_, _, path, _, _| {
        assert_eq!(path, "versions");
        Err(CatalogError::RateLimited(Platform::Modrinth, Some(2300)).into())
    });
    let valid = file(Platform::Modrinth, "pinned");
    let failure = provider(&lookup)
        .get_file(&valid, &target())
        .await
        .unwrap_err();
    assert_eq!(
        (failure.code, failure.retry_after_ms),
        ("rate_limited", Some(2300))
    );
    let lookup = self::lookup(|_, _, path, _, _| panic!("unexpected request {path}"));
    let failure = provider(&lookup)
        .get_file(&file(Platform::Modrinth, "../pinned"), &target())
        .await
        .unwrap_err();
    assert_eq!(failure.code, "identity_mismatch");
    let failure = PlatformProvider::new(&lookup, Instant::now())
        .get_file(&valid, &target())
        .await
        .unwrap_err();
    assert_eq!(failure.code, "timeout");
}
