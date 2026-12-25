//! Exercise task feedback and MCP text with a local draft and simulated test output.
use super::*;
use crate::mcp::{self, tests::context_with_ui};
use crate::test_dir::TestDir;
use crate::upload::{drafts::Drafts, drafts_tests::loaded};

async fn call(ctx: &mcp::tools::Context, name: &str, arguments: Value) -> (String, Value) {
    let result = mcp::tests::checked(ctx, name, arguments).await;
    assert!(!result.is_error, "{result:?}");
    (result.text, result.data)
}

fn client_run(dir: &TestDir) -> Result<(mcp::tools::Context, String, Tests, Context, u64)> {
    let (mut ctx, ui) = context_with_ui();
    mcp::tests::local_account(&ui);
    ctx.drafts = Drafts::new(dir.join("root"));
    let draft = ctx.drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let tests = ctx.drafts.with(&draft, |d| Ok(d.tests.clone()))?;
    let key = task_key(&draft, Target::Join);
    let task = ctx.tasks.begin("Join".into(), key.clone()).unwrap();
    let id = ctx.tasks.active(&key).unwrap();
    let run = tests.begin(Target::Join, "mods".into())?;
    tests.set_task(Target::Join, run, &id, task.cancel.clone());
    tests.set_stage(Target::Join, run, join::Stage::Client);
    let client = Monitor::new(dir, "java", "client");
    client.line("Client log marker");
    tests.lock().join.monitors = vec![Monitor::new(dir, "java", "server"), client];
    Ok((ctx, draft, tests, task, run))
}

#[tokio::test]
async fn join_feedback_survives_polling_and_is_scoped_to_its_run() -> Result<()> {
    let dir = TestDir::new("upload-feedback");
    let (ctx, draft, tests, task, run) = client_run(&dir)?;
    let id = task.id();
    tests.publish_feedback(&task, &draft, run);
    task.event("Client starting");

    let poll = json!({"id":id, "wait_seconds":0});
    let (text, current) = call(&ctx, "task_get", poll.clone()).await;
    assert_eq!(current["next_action"]["kind"], "wait", "{current}");
    assert_eq!(current["next_action"]["arguments"]["after_event"], current["event_id"]);
    assert!(text.contains(&format!("after_event={}", current["event_id"])), "{text}");

    let (_, view) = call(&ctx, "modpack_upload_draft_get", json!({"draft_id":draft})).await;
    let (message, diagnostic) = call(&ctx, "modpack_upload_test_diagnose", json!({"draft_id":draft})).await;
    assert!(message.contains("Client log marker"), "{message}");
    for state in [&current, &view["tests"]["join"], &diagnostic] {
        assert_eq!(state["join_attempts"], 1, "{state}");
        assert_eq!(state["stage"], "client_start", "{state}");
        assert_eq!(state["jfr_status"], "off", "{state}");
        assert!(state["next_action"]["kind"].is_string(), "{state}");
    }
    tests.end(Target::Join, run, None, Some("client failed".into()));
    tests.publish_feedback(&task, &draft, run);
    task.complete(Err(anyhow!("client failed")));

    let retry = tests.begin(Target::Join, "mods".into())?;
    tests.set_stage(Target::Join, retry, join::Stage::Server);
    let (text, previous) = call(&ctx, "task_get", poll).await;
    assert_eq!(previous["status"], "failed");
    assert_eq!(previous["join_attempts"], 1);
    assert_eq!(previous["stage"], "client_start");
    assert_eq!(previous["next_action"]["kind"], "inspect_failure", "{previous}");
    assert!(!text.contains("Call task_get again"), "{text}");
    let (_, view) = call(&ctx, "modpack_upload_draft_get", json!({"draft_id":draft})).await;
    assert_eq!(view["tests"]["join"]["join_attempts"], 2);
    assert_eq!(view["tests"]["join"]["stage"], "server_start");
    tests.end(Target::Join, retry, None, None);
    Ok(())
}

#[tokio::test]
async fn unexplained_stall_recommends_recording_only_after_cancellation_finishes() -> Result<()> {
    let dir = TestDir::new("upload-stall");
    let (ctx, draft, tests, task, run) = client_run(&dir)?;
    tests.lock().join.monitors[1].simulate_stall();
    tests.publish_feedback(&task, &draft, run);
    let poll = json!({"id":task.id(), "wait_seconds":0});
    let (text, stalled) = call(&ctx, "task_get", poll.clone()).await;
    assert!(!text.contains("Call task_get again"), "{text}");
    let action = &stalled["next_action"];
    assert_eq!(action["tool"], "modpack_upload_draft_query");
    assert_eq!(action["arguments"], json!({"action":"diagnose","draft_id":draft,"target":"client","thread_dump":true}));
    let (_, inspected) = call(&ctx, "modpack_upload_test_diagnose", action["arguments"].clone()).await;
    let cancel = &inspected["next_action"];
    assert_eq!(cancel["tool"], "task_cancel", "{inspected}");
    assert_eq!(cancel["arguments"], json!({"id":task.id()}));
    call(&ctx, "task_cancel", cancel["arguments"].clone()).await;
    let (_, waiting) = call(&ctx, "task_get", poll.clone()).await;
    assert_eq!(waiting["next_action"]["kind"], "wait", "{waiting}");
    tests.request_stop(Target::Join, run);
    tests.end(Target::Join, run, None, None);
    tests.publish_feedback(&task, &draft, run);
    let (_, cleanup) = call(&ctx, "task_get", poll.clone()).await;
    assert_eq!(cleanup["next_action"]["kind"], "wait", "{cleanup}");
    task.complete(Err(anyhow!("cancelled")));
    let (text, finished) = call(&ctx, "task_get", poll).await;
    assert_eq!(finished["status"], "cancelled");
    assert_eq!(finished["next_action"]["tool"], "modpack_upload_draft_manage", "{finished}");
    assert_eq!(
        finished["next_action"]["arguments"],
        json!({"action":"test","draft_id":draft,"diagnostics":"exceptions"})
    );
    assert!(text.contains("diagnostics=exceptions"), "{text}");
    Ok(())
}

#[tokio::test]
async fn passed_task_leads_to_review_once_then_player_approval() -> Result<()> {
    let dir = TestDir::new("upload-passed");
    let (ctx, draft, tests, task, run) = client_run(&dir)?;
    tests.pass(Target::Join, run);
    tests.end(Target::Join, run, None, None);
    tests.publish_feedback(&task, &draft, run);
    task.complete(Ok(()));
    let (_, passed) = call(&ctx, "task_get", json!({"id":task.id()})).await;
    assert_eq!(passed["next_action"]["tool"], "modpack_upload_draft_query", "{passed}");
    let (_, view) = call(&ctx, "modpack_upload_draft_get", passed["next_action"]["arguments"].clone()).await;
    let action = &view["tests"]["join"]["next_action"];
    assert_eq!(action["kind"], "confirm_submission", "{view}");
    assert!(action["tool"].is_null());
    Ok(())
}

#[tokio::test]
async fn misplaced_recording_option_points_to_the_start_tool() {
    let (ctx, _ui) = context_with_ui();
    let args = json!({"action":"diagnose","draft_id":"unused","target":"client","diagnostics":"exceptions"});
    let result = mcp::tools::call(&ctx, "modpack_upload_draft_query", &args).await.unwrap();
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("modpack_upload_draft_manage action=test") && text.contains("diagnostics"), "{text}");
}

#[tokio::test]
async fn poll_and_diagnose_stall_using_only_public_mcp_text() -> Result<()> {
    let dir = TestDir::new("upload-feedback-wire");
    let (ctx, draft, tests, task, run) = client_run(&dir)?;
    tests.lock().join.monitors[1].simulate_stall();
    tests.publish_feedback(&task, &draft, run);
    let mut params = json!({"name":"task_get","arguments":{"id":task.id(),"wait_seconds":0}});
    for next in ["modpack_upload_draft_query", "task_cancel"] {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params});
        let mut headers = hyper::HeaderMap::new();
        headers.insert("mcp-protocol-version", mcp::protocol::LEGACY.parse()?);
        let (status, result) = mcp::handle(&ctx, &headers, &serde_json::to_vec(&request)?).await;
        assert_eq!(status, 200);
        let response = result.unwrap();
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{response}");
        assert!(result.get("structuredContent").is_none());
        let text = result["content"][0]["text"].as_str().unwrap();
        let (_, yaml) = text.rsplit_once("\nnext_action:\n").expect("action in public text");
        let action: Value = serde_norway::from_str(yaml)?;
        assert_eq!(action["tool"], next, "{text}");
        params = json!({"name":action["tool"],"arguments":action["arguments"]});
    }
    assert_eq!(params["arguments"]["id"], task.id());
    tests.end(Target::Join, run, None, None);
    task.complete(Ok(()));
    Ok(())
}
