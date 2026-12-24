use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use super::*;
use crate::catalog::dependency::Input;
use crate::catalog::{Dependency, DependencyTarget, Environment, File};
use crate::digests::Digest;

#[derive(Default)]
struct Mock {
    projects: BTreeMap<ProjectRef, Release>,
    files: BTreeMap<FileRef, Release>,
    failures: BTreeMap<ProjectRef, Failure>,
    calls: Mutex<BTreeSet<Lookup>>,
}

impl Mock {
    fn add(&mut self, release: Release) {
        self.projects
            .entry(release.file.project.clone())
            .or_insert_with(|| release.clone());
        self.files.insert(release.file.reference.clone(), release);
    }
}

impl Provider for Mock {
    async fn get_file(&self, file: &FileRef, _target: &Target) -> Result<Release, Failure> {
        self.calls
            .lock()
            .unwrap()
            .insert(Lookup::File(file.clone()));
        self.files
            .get(file)
            .cloned()
            .ok_or_else(|| Failure::new("not_found"))
    }

    async fn select_file(
        &self,
        project: &ProjectRef,
        _target: &Target,
    ) -> Result<Release, Failure> {
        self.calls
            .lock()
            .unwrap()
            .insert(Lookup::Project(project.clone()));
        if let Some(failure) = self.failures.get(project) {
            return Err(failure.clone());
        }
        self.projects
            .get(project)
            .cloned()
            .ok_or_else(|| Failure::new("not_found"))
    }
}

fn release(
    platform: Platform,
    project: &str,
    file: &str,
    dependencies: Vec<Dependency>,
) -> Release {
    Release {
        file: File {
            reference: FileRef {
                platform,
                id: file.to_owned(),
            },
            project: ProjectRef {
                platform,
                id: project.to_owned(),
            },
            name: file.to_owned(),
            version: None,
            filename: format!("{file}.jar"),
            channel: Channel::Release,
            published: String::new(),
            size: 0,
            minecraft: vec!["1.20.1".to_owned()],
            loaders: vec!["forge".to_owned()],
            environment: Environment::default(),
            digests: Vec::new(),
            dependencies,
            url: None,
        },
        name: project.to_owned(),
        slug: project.to_owned(),
        counterpart_slug: None,
        file_dependency_owners: BTreeMap::new(),
        incomplete: false,
        distribution_restricted: false,
    }
}

fn mr(project: &str, file: &str, dependencies: Vec<Dependency>) -> Release {
    release(Platform::Modrinth, project, file, dependencies)
}

fn project_dep(release: &Release, requirement: DependencyRequirement) -> Dependency {
    Dependency {
        target: DependencyTarget::Project(release.file.project.clone()),
        requirement,
    }
}

fn requires(release: &Release) -> Dependency {
    project_dep(release, DependencyRequirement::Required)
}

fn exact(release: &Release) -> Dependency {
    Dependency {
        target: DependencyTarget::File(release.file.reference.clone()),
        requirement: DependencyRequirement::Required,
    }
}

fn auto(release: &Release) -> Input {
    Input {
        project: release.file.project.clone(),
        file: None,
    }
}

fn pin(release: &Release) -> Input {
    Input {
        project: release.file.project.clone(),
        file: Some(release.file.reference.clone()),
    }
}

async fn run(mock: &Mock, mods: Vec<Input>) -> ResolveReport {
    resolve(
        mock,
        ResolveRequest {
            target: Target {
                minecraft: "1.20.1".into(),
                loader: "forge".into(),
            },
            mods,
        },
    )
    .await
}

fn ids(selections: &[Selection]) -> Vec<&str> {
    selections
        .iter()
        .map(|selection| selection.release.file.reference.id.as_str())
        .collect()
}

#[tokio::test]
async fn shares_required_dependencies_and_handles_cycles() {
    let mut a = mr("a", "a1", vec![]);
    let b = mr("b", "b1", vec![requires(&a)]);
    let shared = mr("shared", "shared1", vec![requires(&a)]);
    let ignored = mr("ignored", "ignored1", vec![]);
    a.file
        .dependencies
        .extend([requires(&b), requires(&shared)]);
    a.file.dependencies.extend(
        [
            DependencyRequirement::Optional,
            DependencyRequirement::Embedded,
            DependencyRequirement::Included,
            DependencyRequirement::Tool,
        ]
        .map(|kind| project_dep(&ignored, kind)),
    );
    let c = mr("c", "c1", vec![requires(&shared)]);
    let mut mock = Mock::default();
    for r in [&a, &b, &c, &shared] {
        mock.add(r.clone());
    }

    let report = run(&mock, vec![auto(&c), auto(&a)]).await;

    assert_eq!(ids(&report.resolved_inputs), ["a1", "c1"]);
    assert_eq!(ids(&report.required), ["b1", "shared1"]);
    assert_eq!(
        report.resolved_inputs[0].required_by,
        [b.file.reference, shared.file.reference]
    );
    assert_eq!(
        report.required[1].required_by,
        [a.file.reference, c.file.reference]
    );
    assert!(report.conflicts.is_empty());
    assert!(report.unresolved.is_empty());
    assert!(
        !mock
            .calls
            .lock()
            .unwrap()
            .contains(&Lookup::Project(ignored.file.project))
    );
}

#[tokio::test]
async fn reapplies_delayed_exact_requirement_without_old_branch_or_issues() {
    let missing = mr("missing", "missing1", vec![]);
    let obsolete = mr("obsolete", "obsolete1", vec![]);
    let newest = mr(
        "lib",
        "lib-auto",
        vec![requires(&obsolete), requires(&missing)],
    );
    let correct = mr("correct", "correct1", vec![]);
    let older = mr("lib", "lib-exact", vec![requires(&correct)]);
    let intermediary = mr("middle", "middle1", vec![exact(&older)]);
    let root = mr("a", "a1", vec![requires(&newest), requires(&intermediary)]);
    let mut mock = Mock::default();
    for r in [&root, &intermediary, &newest, &older, &correct, &obsolete] {
        mock.add(r.clone());
    }

    for roots in [
        vec![auto(&root), auto(&newest)],
        vec![auto(&newest), auto(&root)],
    ] {
        let report = run(&mock, roots).await;
        assert_eq!(ids(&report.resolved_inputs), ["a1", "lib-exact"]);
        assert_eq!(ids(&report.required), ["correct1", "middle1"]);
        assert_eq!(
            report.resolved_inputs[1].selected_by,
            SelectedBy::Dependency
        );
        assert_eq!(
            report.resolved_inputs[1].required_by,
            [
                root.file.reference.clone(),
                intermediary.file.reference.clone(),
            ]
        );
        assert!(report.conflicts.is_empty());
        assert!(report.unresolved.is_empty());
    }
}

#[tokio::test]
async fn keeps_pin_checks_its_owner_and_reports_incompatible_closure_and_exact_constraints() {
    let pinned = mr("lib", "pinned", vec![]);
    let wanted = mr("lib", "wanted", vec![]);
    let transitive = mr(
        "transitive",
        "transitive",
        vec![exact(&wanted), requires(&pinned)],
    );
    let root = mr(
        "root",
        "root",
        vec![
            requires(&transitive),
            project_dep(&transitive, DependencyRequirement::Incompatible),
        ],
    );
    let wrong = mr("wrong", "wrong", vec![]);
    let mut invalid_pin = auto(&wrong);
    invalid_pin.file = Some(wanted.file.reference.clone());
    let mut mock = Mock::default();
    for r in [&pinned, &wanted, &transitive, &root] {
        mock.add(r.clone());
    }
    let report = run(&mock, vec![auto(&root), pin(&pinned), invalid_pin]).await;

    assert_eq!(ids(&report.resolved_inputs), ["pinned", "root"]);
    assert_eq!(ids(&report.required), ["transitive"]);
    assert_eq!(
        report.resolved_inputs[0].required_by,
        [transitive.file.reference.clone()]
    );
    assert!(
        !mock
            .calls
            .lock()
            .unwrap()
            .contains(&Lookup::Project(pinned.file.project.clone()))
    );
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(report.unresolved[0].failure.code, "file_project_mismatch");
    let [
        Conflict::FileRequirements { requirements, .. },
        Conflict::Incompatible { source, target },
    ] = &report.conflicts[..]
    else {
        panic!("{:?}", report.conflicts)
    };
    assert_eq!(requirements[0].file, pinned.file.reference);
    assert!(requirements[0].required_by.is_empty());
    assert_eq!(requirements[1].file, wanted.file.reference);
    assert_eq!(
        requirements[1].required_by,
        [transitive.file.reference.clone()]
    );
    assert_eq!(source, &root.file.reference);
    assert_eq!(target, &transitive.file.reference);
}

#[tokio::test]
async fn reports_conflicting_exact_requirements_without_selecting_either_file() {
    let left = mr("lib", "lib-left", vec![]);
    let right = mr("lib", "lib-right", vec![]);
    let a = mr("a", "a1", vec![exact(&left)]);
    let b = mr("b", "b1", vec![exact(&right)]);
    let mut mock = Mock::default();
    for r in [&left, &right, &a, &b] {
        mock.add(r.clone());
    }
    let report = run(&mock, vec![auto(&a), auto(&b)]).await;

    assert!(report.required.is_empty());
    assert!(report.unresolved.is_empty());
    let [Conflict::FileRequirements { requirements, .. }] = &report.conflicts[..] else {
        panic!("{:?}", report.conflicts)
    };
    assert_eq!(requirements[0].required_by, [a.file.reference]);
    assert_eq!(requirements[1].required_by, [b.file.reference]);
}

#[tokio::test]
async fn reports_incomplete_metadata_and_preserves_partial_success_and_source_failures() {
    let missing = mr("missing", "missing1", vec![]);
    let wrong_owner = mr("other", "other1", vec![]);
    let mut beta = mr("lib", "lib-beta", vec![]);
    beta.incomplete = true;
    beta.distribution_restricted = true;
    beta.file.channel = Channel::Beta;
    let mut root = mr(
        "root",
        "root",
        vec![requires(&beta), requires(&missing), exact(&wrong_owner)],
    );
    root.file_dependency_owners.insert(
        wrong_owner.file.reference.clone(),
        ProjectRef {
            platform: Platform::Modrinth,
            id: "unrelated-owner".to_owned(),
        },
    );
    let mut mock = Mock::default();
    for r in [&root, &beta, &wrong_owner] {
        mock.add(r.clone());
    }
    mock.failures.insert(
        missing.file.project,
        Failure {
            retry_after_ms: Some(50),
            ..Failure::new("rate_limited")
        },
    );

    let report = run(&mock, vec![auto(&root)]).await;

    assert_eq!(ids(&report.required), ["lib-beta"]);
    assert_eq!(report.unresolved.len(), 3);
    let failures: BTreeMap<_, _> = report
        .unresolved
        .iter()
        .map(|issue| (issue.failure.code, issue))
        .collect();
    assert_eq!(failures["rate_limited"].failure.retry_after_ms, Some(50));
    for code in ["rate_limited", "incomplete_metadata", "identity_mismatch"] {
        assert_eq!(failures[code].required_by, [root.file.reference.clone()]);
    }
    let codes: Vec<_> = report.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, ["beta_selected", "distribution_restricted"]);
}

#[tokio::test]
async fn unavailable_exact_version_with_known_owner_blocks_automatic_substitution() {
    let unavailable = mr("lib", "lib-missing", vec![]);
    let fallback = mr("lib", "lib-auto", vec![]);
    let mut root = mr("root", "root", vec![exact(&unavailable)]);
    root.file_dependency_owners.insert(
        unavailable.file.reference.clone(),
        unavailable.file.project.clone(),
    );
    let mut mock = Mock::default();
    mock.add(fallback.clone());
    mock.add(root.clone());

    let report = run(&mock, vec![auto(&root), auto(&fallback)]).await;

    assert_eq!(ids(&report.resolved_inputs), ["root"]);
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(
        report.unresolved[0].target,
        DependencyTarget::File(unavailable.file.reference)
    );
    assert_eq!(report.unresolved[0].required_by, [root.file.reference]);
}

#[tokio::test]
async fn incompatible_file_requires_matching_declared_owner() {
    let other = mr("other", "other1", vec![]);
    let mut root = mr(
        "root",
        "root",
        vec![Dependency {
            target: DependencyTarget::File(other.file.reference.clone()),
            requirement: DependencyRequirement::Incompatible,
        }],
    );
    root.file_dependency_owners
        .insert(other.file.reference.clone(), root.file.project.clone());
    let mut mock = Mock::default();
    mock.add(root.clone());
    mock.add(other.clone());

    let report = run(&mock, vec![auto(&root), auto(&other)]).await;

    assert!(report.conflicts.is_empty());
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(report.unresolved[0].failure.code, "identity_mismatch");
    assert_eq!(report.unresolved[0].required_by, [root.file.reference]);
    assert!(
        !mock
            .calls
            .lock()
            .unwrap()
            .contains(&Lookup::File(other.file.reference))
    );
}

#[tokio::test]
async fn reciprocal_project_mapping_unifies_auto_selection_but_preserves_distinct_pins() {
    let mut cf = release(Platform::CurseForge, "shared", "cf", vec![]);
    let mut mr = mr("shared", "mr", vec![]);
    let mut mock = Mock::default();
    mock.add(cf.clone());
    mock.add(mr.clone());
    let report = run(&mock, vec![auto(&cf), auto(&mr)]).await;
    assert_eq!(ids(&report.resolved_inputs), ["cf", "mr"]);
    assert_eq!(report.warnings[0].code, "possible_duplicate");

    mr.counterpart_slug = Some(cf.slug.clone());
    mock.projects.insert(mr.file.project.clone(), mr.clone());
    mock.files.insert(mr.file.reference.clone(), mr.clone());
    let report = run(&mock, vec![auto(&cf), auto(&mr)]).await;
    assert_eq!(ids(&report.resolved_inputs), ["cf", "mr"]);
    assert_eq!(report.warnings[0].code, "possible_duplicate");

    cf.counterpart_slug = Some(mr.slug.clone());
    mock.projects.insert(cf.file.project.clone(), cf.clone());
    mock.files.insert(cf.file.reference.clone(), cf.clone());
    let report = run(&mock, vec![auto(&cf), auto(&mr)]).await;
    assert_eq!(ids(&report.resolved_inputs), ["cf"]);
    assert_eq!(report.warnings[0].code, "cross_platform_merged");
    assert_eq!(
        report.warnings[0].files,
        [cf.file.reference.clone(), mr.file.reference.clone()]
    );
    let report = run(&mock, vec![pin(&cf), pin(&mr)]).await;
    assert_eq!(ids(&report.resolved_inputs), ["cf", "mr"]);
    let [Conflict::FileRequirements { requirements, .. }] = report.conflicts.as_slice() else {
        panic!("different pinned files require a conflict, got {:?}", report.conflicts);
    };
    assert_eq!(requirements[0].file, cf.file.reference);
    assert_eq!(requirements[1].file, mr.file.reference);
}

#[tokio::test]
async fn matching_digest_deduplicates_an_explicit_pin_and_a_dependency() {
    let mut cf = release(Platform::CurseForge, "unrelated-slug", "cf", vec![]);
    let mut mr = mr("other", "mr", vec![]);
    let sha1 = Digest {
        algorithm: Algorithm::Sha1,
        value: "1".repeat(40),
    };
    cf.file.digests.push(sha1.clone());
    mr.file.digests.push(sha1);
    let root = self::mr("root", "root", vec![exact(&cf)]);
    let mut mock = Mock::default();
    for r in [&cf, &mr, &root] {
        mock.add(r.clone());
    }

    let report = run(&mock, vec![pin(&mr), auto(&root)]).await;

    assert_eq!(ids(&report.resolved_inputs), ["mr", "root"]);
    assert!(report.required.is_empty());
    assert!(report.conflicts.is_empty());
    assert_eq!(report.resolved_inputs[0].required_by, [root.file.reference]);
    assert_eq!(report.warnings[0].code, "cross_platform_merged");
}

#[tokio::test]
async fn incompatible_file_matches_an_already_known_identical_counterpart() {
    let mut cf = release(Platform::CurseForge, "shared", "cf", vec![]);
    let mut mr = mr("shared", "mr", vec![]);
    mr.counterpart_slug = Some(cf.slug.clone());
    let digest = Digest {
        algorithm: Algorithm::Sha1,
        value: "1".repeat(40),
    };
    cf.file.digests.push(digest.clone());
    mr.file.digests.push(digest);
    let root = self::mr(
        "root",
        "root",
        vec![Dependency {
            target: DependencyTarget::File(cf.file.reference.clone()),
            requirement: DependencyRequirement::Incompatible,
        }],
    );
    let mut mock = Mock::default();
    for r in [&cf, &mr, &root] {
        mock.add(r.clone());
    }

    let report = run(&mock, vec![auto(&cf), pin(&mr), auto(&root)]).await;

    assert!(matches!(
        report.conflicts.as_slice(),
        [Conflict::Incompatible { source, target }]
            if source == &root.file.reference && target == &mr.file.reference
    ));
    assert!(
        !mock
            .calls
            .lock()
            .unwrap()
            .contains(&Lookup::File(cf.file.reference))
    );
}

#[tokio::test]
async fn reports_resolution_limit_for_oscillating_exact_requirements() {
    let older = mr("lib", "older", vec![]);
    let newest = mr("lib", "newest", vec![exact(&older)]);
    let mut mock = Mock::default();
    mock.add(newest.clone());
    mock.add(older);

    let report = run(&mock, vec![auto(&newest)]).await;

    assert!(
        report
            .unresolved
            .iter()
            .any(|issue| issue.failure.code == "resolution_limit")
    );
}
