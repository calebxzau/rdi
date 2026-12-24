//! Read-only platform declarations, independent of upload drafts and local JARs.
mod models;
mod provider;
mod resolver;

pub(crate) use models::*;
pub(crate) use provider::PlatformProvider;
pub(crate) use resolver::resolve;

#[cfg(test)]
mod live_tests;
