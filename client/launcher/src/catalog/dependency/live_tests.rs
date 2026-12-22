use super::*;
use crate::catalog::{Platform, Target, search::Handle};
use std::time::Duration;
use tokio::time::Instant;

#[tokio::test]
#[ignore = "Reads live CF and MR declarations for Create and a Create add-on. No downloads."]
async fn real_mod_dependency_mixed_create() {
    let search = Handle::launcher().get().await.unwrap();
    let lookup = &search.get;
    let deadline = Instant::now() + Duration::from_secs(60);
    let target = Target {
        minecraft: "1.21.1".into(),
        loader: "neoforge".into(),
    };
    let provider = PlatformProvider::new(lookup, deadline);
    let (addon, create) = tokio::try_join!(
        lookup.project(Platform::CurseForge, "createaddition", true, deadline),
        lookup.project(Platform::Modrinth, "create", true, deadline),
    )
    .unwrap();
    let addon = Input {
        project: addon.project.reference.clone(),
        file: None,
    };
    let request = |mods| ResolveRequest {
        target: target.clone(),
        mods,
    };
    let first = resolve(&provider, request(vec![addon.clone()])).await;
    assert!(first.unresolved.is_empty(), "{:?}", first.unresolved);
    assert!(
        first.required.iter().any(|d| d.release.slug == "create"),
        "{first:?}"
    );
    let pinned = provider
        .select_file(&create.project.reference, &target)
        .await
        .unwrap();
    let file = pinned.file.reference;
    let second = resolve(
        &provider,
        request(vec![
            addon,
            Input {
                project: create.project.reference.clone(),
                file: Some(file.clone()),
            },
        ]),
    )
    .await;
    eprintln!(
        "CF add-on {:?}, MR Create {:?}, extra required {} -> {}, warnings {:?}",
        first.resolved_inputs[0].release.file.reference,
        file,
        first.required.len(),
        second.required.len(),
        second.warnings
    );
    assert!(second.unresolved.is_empty(), "{:?}", second.unresolved);
    assert!(second.conflicts.is_empty(), "{:?}", second.conflicts);
    assert_eq!(second.resolved_inputs.len(), 2);
    assert!(
        second
            .resolved_inputs
            .iter()
            .any(|s| s.selected_by == SelectedBy::Pinned && s.release.file.reference == file)
    );
    assert!(!second.required.iter().any(|d| d.release.slug == "create"));
}
