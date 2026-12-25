use super::{JfrStatus, Slot, Status, Value, join, json};
use crate::upload::diagnostics::Monitor;

pub(super) struct RepeatedFailure {
    stage: Option<&'static str>,
    evidence: String,
    count: u64,
    last_attempt: u64,
}

pub(super) fn extend(value: &mut Value, feedback: Value) {
    if let (Some(value), Value::Object(feedback)) = (value.as_object_mut(), feedback) {
        value.extend(feedback);
    }
}

use crate::mcp::dispatch::{InternalOp, public_call};

pub(super) fn action(kind: &str, instruction: String, op: InternalOp, arguments: Value) -> Value {
    let mut next = public_call(op, arguments);
    next["kind"] = json!(kind);
    next["instruction"] = json!(instruction);
    next
}

impl Slot {
    pub(super) fn update_repeated_failure(&mut self) {
        let Some(evidence) = self
            .failure_evidence
            .clone()
            .filter(|_| self.state.status == Status::Failed && !self.stop_requested)
        else {
            self.repeated_failure = None;
            return;
        };
        let stage = self.state.stage;
        let count = self
            .repeated_failure
            .as_ref()
            .filter(|previous| previous.last_attempt + 1 == self.run && previous.stage == stage && previous.evidence == evidence)
            .map_or(1, |previous| previous.count + 1);
        self.repeated_failure = Some(RepeatedFailure {
            stage,
            evidence,
            count,
            last_attempt: self.run,
        });
    }

    pub(super) fn feedback(&self, draft_id: &str) -> Value {
        let status = self.state.status;
        let jfr = if status == Status::NotRun || !self.record_exceptions {
            JfrStatus::Off
        } else if let Some(recording) = &self.recording {
            recording.status(self.active)
        } else if self.active {
            JfrStatus::Pending
        } else {
            JfrStatus::Unavailable
        };
        let stage = self
            .state
            .stage
            .unwrap_or(if status == Status::Passed { "complete" } else { "not_run" });
        let repeated = self.repeated_failure.as_ref().filter(|previous| {
            previous.count >= 2 && previous.last_attempt == self.run && status == Status::Failed
        }).map(|previous| {
            json!({"count": previous.count, "stage": previous.stage, "evidence": previous.evidence, "last_attempt": previous.last_attempt})
        });
        json!({
            "draft_id": draft_id,
            "stage": stage,
            "join_attempts": self.run,
            "jfr_status": jfr.name(),
            "repeated_failure": repeated,
            "next_action": self.next_action(draft_id, stage, jfr),
        })
    }

    fn next_action(&self, draft_id: &str, stage: &str, jfr: JfrStatus) -> Value {
        let task = self.state.task.as_deref();
        let status = self.state.status;
        let wait = || {
            if let Some(id) = task {
                action("wait", format!("Follow task_get id={id}."), InternalOp::TaskGet, json!({"id": id}))
            } else {
                action(
                    "wait",
                    format!("Check modpack_upload_draft_query action=get draft_id={draft_id} for the test task ID."),
                    InternalOp::DraftGet,
                    json!({"draft_id": draft_id}),
                )
            }
        };
        let server = stage == join::Stage::Server.name();
        let monitor = self.monitors.get(usize::from(!server));
        let observed = monitor.map(Monitor::observation).unwrap_or_default();
        let target = if server { "join_server" } else { "client" };
        let diagnose = |kind, instruction: String| {
            action(
                kind,
                instruction,
                InternalOp::DraftDiagnose,
                json!({"draft_id": draft_id, "target": target, "thread_dump": true}),
            )
        };
        let call = format!("modpack_upload_draft_query action=diagnose draft_id={draft_id} target={target} thread_dump=true");
        let repeated = self
            .repeated_failure
            .as_ref()
            .is_some_and(|failure| failure.count >= 2 && failure.last_attempt == self.run);
        let failure_hint = if repeated {
            " The same evidence recurred in consecutive tests. Stop speculative fixes and report the blocker if there is no new evidence."
        } else {
            ""
        };
        let retry =
            stage == join::Stage::Client.name() && observed.inconclusive && jfr == JfrStatus::Off && self.failure_evidence.is_none();

        if self.active {
            if self.stop_requested || self.cancel.as_ref().is_some_and(|cancel| cancel.cancelled()) || status == Status::Passed {
                return wait();
            }
            if observed.dialog {
                if observed.consulted {
                    return json!({"kind": "review_evidence", "instruction": "Check the reported dialog with the player. Follow the test if loading resumes, or report the window and its evidence if it remains blocked."});
                }
                return diagnose(
                    "inspect_dialog",
                    format!(
                        "Check the reported window or dialog with {call}. Inspect any available client JFR exceptions before cancelling."
                    ),
                );
            }
            if observed.stalled {
                if !server && jfr != JfrStatus::Off {
                    if observed.jfr_inspected {
                        return json!({"kind": "review_evidence", "instruction": "Review the client JFR report, its timing and the thread sample. If they add no evidence and loading still has not resumed, report the blocker."});
                    }
                    return diagnose(
                        "diagnose_jfr",
                        format!(
                            "Read the client JFR exceptions with {call} before cancelling. If no new evidence emerges, report the blocker."
                        ),
                    );
                }
                if retry && let Some(id) = task {
                    return action(
                        "cancel_for_exceptions",
                        format!(
                            "The server is ready and the client diagnostics were inconclusive. Confirm no loading is in progress. Call task_cancel id={id}, then follow task_get until terminal. Retry the unchanged draft once with modpack_upload_draft_manage action=test draft_id={draft_id} diagnostics=exceptions."
                        ),
                        InternalOp::TaskCancel,
                        json!({"id": id}),
                    );
                }
                if observed.consulted && observed.actionable {
                    return json!({"kind": "review_evidence", "instruction": "Review the reported logs or blocked threads. Follow the test if loading is progressing. If the evidence identifies a blocker, report it before changing the draft."});
                }
                if observed.consulted && observed.inconclusive {
                    return json!({"kind": "review_evidence", "instruction": "Check the available evidence for loading progress. If it remains inconclusive and the test still makes no progress, report the blocker."});
                }
                return diagnose(
                    "diagnose",
                    format!(
                        "Check for dialogs, active loading or blocked threads with {call}. A background image alone does not identify a faulty mod. Continue waiting if loading is progressing."
                    ),
                );
            }
            return wait();
        }

        if retry && matches!(status, Status::Failed | Status::Stopped) {
            let confirm = task.map(|id| format!("Confirm task_get id={id} is terminal. ")).unwrap_or_default();
            return action(
                "retry_exceptions",
                format!(
                    "{confirm}Retry the unchanged draft once with modpack_upload_draft_manage action=test draft_id={draft_id} diagnostics=exceptions.{failure_hint}"
                ),
                InternalOp::DraftTest,
                json!({"draft_id": draft_id, "diagnostics": "exceptions"}),
            );
        }

        match status {
            Status::Passed => action(
                "review_draft",
                format!(
                    "Use modpack_upload_draft_query action=get draft_id={draft_id} mods=review to verify the current target, version, form and mod sides. Confirm them with the player before submission."
                ),
                InternalOp::DraftGet,
                json!({"draft_id": draft_id, "mods": "review"}),
            ),
            Status::Failed if monitor.is_some() => {
                if observed.consulted {
                    json!({"kind": "review_evidence", "instruction": format!("Check the captured logs and diagnostic evidence. If they give no new lead, report the blocker.{failure_hint}")})
                } else {
                    diagnose(
                        "inspect_failure",
                        format!("Read the failure logs and associated evidence with {call}.{failure_hint}"),
                    )
                }
            }
            Status::Failed => action(
                "inspect_failure",
                format!(
                    "Check the failure and use modpack_upload_draft_query action=analyze draft_id={draft_id} to review preflight evidence.{failure_hint}"
                ),
                InternalOp::DraftAnalyze,
                json!({"draft_id": draft_id}),
            ),
            Status::Stopped if !server && jfr == JfrStatus::Available && !observed.jfr_inspected => diagnose(
                "diagnose_jfr",
                format!("Read the preserved client JFR snapshot with {call} before deciding whether to retry."),
            ),
            Status::Stopped => {
                json!({"kind": "review_evidence", "instruction": "Review captured evidence before another test. Report the blocker if no new evidence supports a change."})
            }
            _ => action(
                "review_preflight",
                format!("Review modpack_upload_draft_query action=analyze draft_id={draft_id} before starting a join test."),
                InternalOp::DraftAnalyze,
                json!({"draft_id": draft_id}),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jfr_stalls_and_server_stalls_do_not_trigger_another_recording() {
        let root = crate::test_dir::TestDir::new("rdi-diagnose-retry");
        let mut slot = Slot::default();
        slot.run = 2;
        slot.active = true;
        slot.state.status = Status::Running;
        slot.state.task = Some("task".into());
        slot.state.stage = Some("server_start");
        slot.monitors = vec![Monitor::new(&root, "java", "server"), Monitor::new(&root, "java", "client")];
        slot.monitors[0].simulate_stall();
        let server = slot.feedback("draft");
        assert_eq!(server["next_action"]["arguments"]["target"], "join_server");
        slot.monitors[0].diagnose(0, None, false);
        assert_eq!(slot.feedback("draft")["next_action"]["kind"], "review_evidence");
        slot.state.stage = Some("client_start");
        slot.record_exceptions = true;
        slot.monitors[1].simulate_stall();
        assert_eq!(slot.feedback("draft")["next_action"]["kind"], "diagnose_jfr");
        slot.monitors[1].line("Loading textures");
        assert_eq!(slot.feedback("draft")["next_action"]["kind"], "wait");
    }

    #[test]
    fn repeated_failures_require_specific_evidence_and_consecutive_attempts() {
        let mut slot = Slot::default();
        slot.state.status = Status::Failed;
        slot.state.stage = Some("client_start");
        slot.run = 1;
        slot.update_repeated_failure();
        assert!(slot.feedback("d")["repeated_failure"].is_null());
        slot.failure_evidence = Some("network channels: mod:sync".into());
        slot.update_repeated_failure();
        assert!(slot.feedback("d")["repeated_failure"].is_null());
        slot.run += 1;
        slot.update_repeated_failure();
        assert_eq!(slot.feedback("d")["repeated_failure"]["count"], 2);
        slot.run += 1;
        slot.failure_evidence = Some("network channels: other:sync".into());
        slot.update_repeated_failure();
        assert!(slot.feedback("d")["repeated_failure"].is_null());
        slot.run += 1;
        slot.state.status = Status::Stopped;
        slot.update_repeated_failure();
        assert!(slot.feedback("d")["repeated_failure"].is_null());
        assert_eq!(slot.feedback("d")["join_attempts"], 4);
    }
}
