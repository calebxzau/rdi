use crate::catalog::{Channel, DependencyTarget, File, FileRef, ProjectRef, Target};

#[derive(Clone, Debug)]
pub(crate) struct Input {
    pub project: ProjectRef,
    pub file: Option<FileRef>,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolveRequest {
    pub target: Target,
    pub mods: Vec<Input>,
}

/// Only a verified one-to-one mapping may populate counterpart_slug.
#[derive(Clone, Debug)]
pub(crate) struct Release {
    pub file: File,
    pub name: String,
    pub slug: String,
    pub counterpart_slug: Option<String>,
    /// Modrinth may declare both the exact version and its expected owner.
    pub file_dependency_owners: std::collections::BTreeMap<FileRef, ProjectRef>,
    /// Keep usable evidence even if some declarations could not be decoded.
    pub incomplete: bool,
    pub distribution_restricted: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub file: FileRef,
    pub version: Option<String>,
    pub channel: Channel,
}

#[derive(Clone, Debug)]
pub(crate) struct Failure {
    pub code: &'static str,
    pub candidates: Vec<Candidate>,
    pub retry_after_ms: Option<u64>,
}

impl Failure {
    pub fn new(code: &'static str) -> Self {
        Self {
            code,
            candidates: Vec::new(),
            retry_after_ms: None,
        }
    }
}

/// Implementations check IDs, file ownership (when known) and exact target tags.
/// A file target may only specify a version ID. Its real project comes from the response.
pub(crate) trait Provider: Sync {
    fn get_file(
        &self,
        file: &FileRef,
        target: &Target,
    ) -> impl Future<Output = Result<Release, Failure>> + Send;
    fn select_file(
        &self,
        project: &ProjectRef,
        target: &Target,
    ) -> impl Future<Output = Result<Release, Failure>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedBy {
    Pinned,
    Dependency,
    Auto,
}

#[derive(Clone, Debug)]
pub(crate) struct Selection {
    pub release: Release,
    pub selected_by: SelectedBy,
    pub required_by: Vec<FileRef>,
}

#[derive(Clone, Debug)]
pub(crate) struct Unresolved {
    pub target: DependencyTarget,
    pub required_by: Vec<FileRef>,
    pub failure: Failure,
}

#[derive(Clone, Debug)]
pub(crate) struct Requirement {
    pub file: FileRef,
    /// Empty for a user pin.
    pub required_by: Vec<FileRef>,
}

#[derive(Clone, Debug)]
pub(crate) enum Conflict {
    FileRequirements {
        project: ProjectRef,
        requirements: Vec<Requirement>,
    },
    Incompatible {
        source: FileRef,
        target: FileRef,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Warning {
    pub code: &'static str,
    pub files: Vec<FileRef>,
}

#[derive(Debug, Default)]
pub(crate) struct ResolveReport {
    pub resolved_inputs: Vec<Selection>,
    pub required: Vec<Selection>,
    pub conflicts: Vec<Conflict>,
    pub unresolved: Vec<Unresolved>,
    pub warnings: Vec<Warning>,
}
