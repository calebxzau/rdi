//! Read-only platform declarations, independent of upload drafts and local JARs.
mod models;
mod provider;
mod resolver;
mod slugs;

pub(crate) use models::*;
pub(crate) use provider::PlatformProvider;
pub(crate) use resolver::resolve;
use slugs::counterpart_slug;

#[cfg(test)]
mod live_tests;
