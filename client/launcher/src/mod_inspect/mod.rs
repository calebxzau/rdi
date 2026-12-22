//! Static evidence from immutable JAR snapshots. No class loading or extraction.
mod archive;
pub(crate) mod bytecode;
pub(crate) mod file;
pub(crate) mod store;

use crate::tasks::Cancellation;
use archive::{JarReader, text_path, valid_path};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) const MAX_JAR: usize = 256 << 20;
const MAX_EXPANDED: u64 = 512 << 20;
const MAX_REPORT: usize = 64 << 20;

#[derive(Clone, Debug)]
pub(crate) struct InspectError {
    pub code: &'static str,
    pub message: String,
    pub field: Option<String>,
    pub retry_after_ms: Option<u64>,
}

impl InspectError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            field: None,
            retry_after_ms: None,
        }
    }
    pub fn invalid(field: &str) -> Self {
        Self {
            field: Some(field.chars().take(64).collect()),
            ..Self::new(
                "invalid_arguments",
                "Check the field against the selected view and file source.",
            )
        }
    }
    pub fn timeout() -> Self {
        Self::new("timeout", "The inspection deadline expired.")
    }
    pub fn fatal(&self) -> bool {
        matches!(self.code, "limit_exceeded" | "timeout" | "cancelled")
    }
}

pub(crate) fn valid_resource_id(id: &str) -> bool {
    let Some((ns, path)) = id.split_once(':') else {
        return false;
    };
    let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b);
    id.len() <= 256
        && !ns.is_empty()
        && !path.is_empty()
        && ns.bytes().all(valid)
        && path.bytes().all(|b| b == b'/' || valid(b))
}

#[derive(Default, Debug, Serialize)]
pub(crate) struct Coverage {
    pub scope: Vec<String>,
    pub scanned: usize,
    pub skipped: usize,
    pub unresolved: usize,
    pub complete: bool,
}

pub(crate) struct ScanContext {
    pub results: Vec<Value>,
    pub coverage: Coverage,
    pub issues: Vec<Value>,
    expanded: u64,
    weight: usize,
    deadline: Instant,
    cancel: Cancellation,
    text: bool,
}

impl Default for ScanContext {
    fn default() -> Self {
        Self {
            results: vec![],
            coverage: Coverage {
                complete: true,
                scope: vec!["outer_jar".into()],
                ..Default::default()
            },
            issues: vec![],
            expanded: 0,
            weight: 0,
            deadline: Instant::now() + Duration::from_secs(60),
            cancel: Cancellation::default(),
            text: false,
        }
    }
}

impl ScanContext {
    pub fn check(&self) -> Result<(), InspectError> {
        if self.cancel.cancelled() {
            Err(InspectError::new("cancelled", "Inspection cancelled."))
        } else if Instant::now() >= self.deadline {
            Err(InspectError::timeout())
        } else {
            Ok(())
        }
    }
    pub fn scope(&mut self, rule: &str) {
        if !self.coverage.scope.iter().any(|s| s == rule) {
            self.coverage.scope.push(rule.into());
        }
    }
    pub fn scanned(&mut self) {
        self.coverage.scanned += 1;
    }
    fn issue(&mut self, code: &'static str, path: &str) {
        self.coverage.complete = false;
        if let Some(v) = self.issues.iter_mut().find(|i| i["code"] == code) {
            v["count"] = json!(v["count"].as_u64().unwrap_or_default() + 1);
        } else if self.issues.len() < 10 {
            self.issues.push(
                json!({"code":code, "path":path.chars().take(512).collect::<String>(), "count":1}),
            );
        }
    }
    pub fn skip(&mut self, code: &'static str, path: &str) {
        self.coverage.skipped += 1;
        self.issue(code, path);
    }
    pub fn unresolved(&mut self, code: &'static str, path: &str) {
        self.coverage.unresolved += 1;
        self.issue(code, path);
    }
    pub fn push(&mut self, mut row: Value) -> Result<(), InspectError> {
        self.check()?;
        let mut size = row.to_string().len();
        if !self.text && size > 32 * 1024 {
            let mut short = json!({"snippet_truncated":true});
            for key in [
                "path",
                "pointer",
                "section",
                "evidence",
                "class_name",
                "method",
                "offset",
                "kind",
                "resource_id",
            ] {
                if let Some(value) = row.get(key) {
                    short[key] = match value.as_str() {
                        Some(s) => Value::String(s.chars().take(512).collect()),
                        None if value.is_number() => value.clone(),
                        _ => Value::Null,
                    };
                }
            }
            row = short;
            size = row.to_string().len();
        }
        // Include per-record overhead as well as payload in the working-set limit.
        self.weight += size + 256;
        if self.weight > MAX_REPORT {
            return Err(InspectError::new(
                "limit_exceeded",
                "Too many matches. Narrow the query or select a class.",
            ));
        }
        self.results.push(row);
        Ok(())
    }
}

pub(crate) struct Report {
    pub results: Vec<Value>,
    pub coverage: Coverage,
    pub issues: Vec<Value>,
    pub weight: usize,
}

pub(crate) fn scan(
    data: std::sync::Arc<Vec<u8>>,
    bytecode: bool,
    args: &Value,
    deadline: Instant,
    cancel: Cancellation,
) -> Result<Report, InspectError> {
    let view = args["view"].as_str().unwrap_or_default();
    let mut ctx = ScanContext {
        deadline,
        cancel,
        text: view == "read",
        ..Default::default()
    };
    let mut jar = JarReader::open(data, &ctx)?;
    if !matches!(view, "read" | "metadata") {
        jar.report_skips(&mut ctx, view != "entries");
    }
    let scan = if bytecode { bytecode::scan } else { file::scan };
    match scan(&mut jar, &mut ctx, args) {
        Err(err) if err.code == "limit_exceeded" && !ctx.results.is_empty() => {
            ctx.issue(err.code, "")
        }
        other => other?,
    }
    ctx.check()?;
    ctx.results.sort_by(|a, b| {
        let by = |key: &str| a[key].as_str().cmp(&b[key].as_str());
        by("path")
            .then_with(|| by("pointer"))
            .then_with(|| by("method"))
            .then_with(|| a["offset"].as_u64().cmp(&b["offset"].as_u64()))
            .then_with(|| by("evidence"))
            .then_with(|| by("resource_id"))
    });
    Ok(Report {
        results: ctx.results,
        coverage: ctx.coverage,
        issues: ctx.issues,
        weight: ctx.weight,
    })
}
