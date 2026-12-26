use super::*;

mod game_api;
#[cfg(all(windows, debug_assertions))]
mod dm_live;

#[test]
fn pack_removal_and_game_admission_exclude_each_other() {
    let sessions = Sessions::default();
    let id = sessions.admit("单机", "local_a", false).unwrap().unwrap();
    assert!(sessions.reserve_pack_removal("local_a").is_err());
    sessions.mark_exited(&id, None);

    let removal = sessions.reserve_pack_removal("local_a").unwrap();
    assert!(sessions.reserve_pack_removal("local_a").is_err());
    assert!(sessions.admit("单机", "local_a", true).is_err());
    assert!(sessions.admit_room("游玩", "local_a", true).is_err());
    assert!(sessions.admit("单机", "local_b", false).unwrap().is_some());

    drop(removal);
    assert!(sessions.admit("单机", "local_a", false).unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires JDK 25"]
async fn managed_java_shutdown_keeps_the_lease_and_requires_a_final_receipt() {
    use crate::ipc::interop::{compile_fixture, jdk_command};
    use std::time::Duration;
    let root = crate::test_dir::TestDir::new("managed-ipc");
    compile_fixture(&root).unwrap();
    let sessions = Sessions::default();
    let journal = root.join("running_games.json");
    sessions.set_journal(journal.clone());
    let mut ids = vec![];
    for outcome in ["confirmed", "failed", "lost"] {
        let id = sessions.admit_room(outcome, outcome, false).unwrap().unwrap();
        let mut cmd = vec![jdk_command("java").get_program().to_string_lossy().to_string()];
        sessions.ipc_args(&id, &mut cmd).await.unwrap();
        cmd.extend(["-cp".into(), root.display().to_string(), "Interop".into(), outcome.into()]);
        sessions.expect_game_tools(&id);
        spawn_and_watch(&sessions, &id, &cmd, &root, outcome, None, Some(("1.21.1", "neoforge"))).unwrap();
        ids.push(id);
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ids.iter().all(|id| sessions.connection(id).is_ok_and(|link| {
            link.events().borrow().state.as_ref().is_some_and(|s| s["hosting"] == true)
        })) { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    sessions.stop(&ids[0], false).unwrap();
    assert!(!sessions.stop_requested(&ids[1]));
    sessions.begin_close();
    assert!(sessions.reserve_pack_removal("failed").is_err());
    assert!(sessions.awaiting_games());
    tokio::time::timeout(Duration::from_secs(10), async {
        while sessions.awaiting_games() || !recovery::read_strict(&journal).unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.unwrap();
    for (view, expected) in sessions.views().iter().zip(["同步完成", "同步失败", "同步未确认"]) {
        let message = view.exit_message.as_deref().unwrap();
        assert!(message.contains(expected), "{message}, {:?}", sessions.lines(&view.id));
        assert_eq!(sessions.0.lock().unwrap().list.iter().find(|s| s.id == view.id).unwrap().lifecycle.restart_safe(), expected == "同步完成");
    }
    assert!(recovery::read_strict(&journal).unwrap().is_empty());
}

#[test]
fn offline_accounts_match_java_name_uuids() {
    // UUID.nameUUIDFromBytes("OfflinePlayer:Steve") in Java.
    assert_eq!(offline_account(" Steve ").unwrap().uuid, "5627dd98-e6be-3c21-b8a8-e92344183641");
    let a = offline_account("玩家_1").unwrap();
    assert_eq!((a.access_token.as_str(), a.user_type.as_str()), ("0", "legacy"));
    assert_eq!(offline_account("").err().unwrap().to_string(), "请输入游戏昵称");
    assert_eq!(offline_account("a b").err().unwrap().to_string(), "游戏昵称不能包含空格");
    assert_eq!(
        offline_account("12345678901234567").err().unwrap().to_string(),
        "游戏昵称最多16个字符"
    );
}

#[test]
fn duplicate_check_counts_running_sessions() {
    let s = Sessions::default();
    let first = s.admit("单机 - A", "local_a", false).unwrap().unwrap();
    assert!(s.admit("单机 - A", "local_a", false).unwrap().is_none());
    let second = s.admit("单机 - A", "local_a", true).unwrap().unwrap();
    assert_eq!(s.alive_count("local_a"), 2);
    s.stop(&first, false).unwrap();
    s.stop(&second, true).unwrap();
    assert_eq!(s.alive_count("local_a"), 2);
    s.finish_cancelled_preparation(&first);
    s.finish_cancelled_preparation(&second);
    assert_eq!(s.alive_count("local_a"), 0);
    let views = s.views();
    assert_eq!(views[0].exit_message.as_deref(), Some("已停止"));
    assert_eq!(views[1].exit_message.as_deref(), Some("已停止"));
    assert!(s.stop("missing", false).is_err());
}

#[test]
fn stop_kills_a_running_process_and_attach_after_stop_kills_it_too() {
    let s = Sessions::default();
    let sleeper = || {
        if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/c", "ping -n 30 127.0.0.1 >NUL"])
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("sleep").arg("30").spawn().unwrap()
        }
    };
    let id = s.admit("t", "v", false).unwrap().unwrap();
    let child = s.attach(&id, sleeper(), None).unwrap();
    assert!(s.views()[0].running);
    s.stop(&id, true).unwrap();
    assert!(child.lock().unwrap().wait().is_ok());
    assert_eq!(s.alive_count("v"), 0);
    let late = s.admit("t", "v", false).unwrap().unwrap();
    s.stop(&late, false).unwrap();
    assert!(s.attach(&late, sleeper(), None).is_none());
}

#[test]
fn shutdown_during_spawn_keeps_the_child_until_it_exits() {
    let sessions = Sessions::default();
    let id = sessions.admit_room("test", "version", false).unwrap().unwrap();
    sessions.expect_game_tools(&id);
    sessions.begin_spawn(&id).unwrap();
    let process = sleeper();
    sessions.begin_close();
    assert!(sessions.admit("new", "other", true).is_err());
    let child = sessions.attach(&id, process, None).unwrap();
    sessions.force_stalled(&id);
    assert!(child.lock().unwrap().try_wait().unwrap().is_none());
    assert!(sessions.awaiting_games());
    assert!(sessions.reserve_pack_removal("version").is_err());
    sessions.stop(&id, true).unwrap();
    assert!(!sessions.awaiting_games());
}

fn sleeper() -> std::process::Child {
    if cfg!(windows) {
        std::process::Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >NUL"])
            .spawn()
            .unwrap()
    } else {
        std::process::Command::new("sleep").arg("30").spawn().unwrap()
    }
}

/// The same process, without the Java image check (the test processes are not Java).
fn same_process(entry: &recovery::Entry) -> bool {
    recovery::identity(entry.pid).is_some_and(|(started, _)| started == entry.started_at)
}

#[test]
fn orphan_games_hold_leases_without_becoming_controllable() {
    let dir = std::env::temp_dir().join(format!("rdi-recovery-{}", uuid::Uuid::now_v7()));
    let journal = dir.join("running_games.json");
    let first = Sessions::default();
    first.set_journal(journal.clone());
    let room = first.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    let child = first.attach(&room, sleeper(), Some(55668)).unwrap();
    let local = first.admit("单机 - A", "local_a", false).unwrap().unwrap();
    let local_child = first.attach(&local, sleeper(), Some(1)).unwrap();
    let recorded = recovery::read_strict(&journal).unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!((recorded[0].room, recorded[0].room_port), (true, Some(55668)));
    assert_eq!(
        (recorded[1].room, recorded[1].room_port),
        (false, None),
        "a local game has no room port"
    );

    // A launcher started after a crash: the old store is gone, the processes still run.
    let second = Sessions::default();
    second.set_journal(journal.clone());
    assert_eq!(second.recover_matching(same_process), 2);
    assert_eq!(second.recover_matching(same_process), 0, "already in the list");
    assert!(second.views().is_empty());
    assert_eq!(second.alive_count("pack_1"), 1);
    assert!(second.admit_room("游玩 房间", "pack_1", true).is_err());
    assert!(second.reserve_pack_removal("LOCAL_A").is_err());
    assert!(second.stop(&room, true).is_err());
    second.stop_all(true);
    for proc in [child, local_child] {
        let mut proc = proc.lock().unwrap();
        assert!(proc.try_wait().unwrap().is_none());
        proc.kill().unwrap();
        proc.wait().unwrap();
    }
    for _ in 0..50 {
        if recovery::read_strict(&journal).unwrap().is_empty() { break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(recovery::read_strict(&journal).unwrap().is_empty());
    assert!(second.reserve_pack_removal("LOCAL_A").is_ok());

    // Nothing matches any more: the next launcher finds nothing and keeps the file empty.
    let third = Sessions::default();
    third.set_journal(journal.clone());
    recovery::write(&journal, &recorded).unwrap();
    assert_eq!(third.recover_matching(same_process), 0);
    assert!(recovery::read_strict(&journal).unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn console_lines_are_capped_and_cleared() {
    let s = Sessions::default();
    let id = s.admit("t", "v", false).unwrap().unwrap();
    for i in 0..(MAX_LOG_LINES + 10) {
        s.append(&id, format!("line {i}"));
    }
    let lines = s.lines(&id);
    assert_eq!(lines.len(), MAX_LOG_LINES);
    assert_eq!(lines[0], "line 10");
    s.clear(&id);
    assert!(s.lines(&id).is_empty());
    let long = bounded_lines(vec!["x".repeat(10_000); 100]);
    assert_eq!(long[0].len(), 4096);
    assert_eq!(long.len(), 1_000_000 / (4096 * 6 + 8));
}

#[test]
fn early_display_cleanup_and_window_arguments() {
    let dir = std::env::temp_dir().join(format!("rdi-j5a-play-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::create_dir_all(dir.join("mods")).unwrap();
    std::fs::write(
        dir.join("config/fml.toml"),
        "earlyWindowControl = true\n  earlyWindowProvider = \"rdiearlywindow\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("mods/rdi-early-display.jar"), b"x").unwrap();
    clean_early_display(&dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("config/fml.toml")).unwrap(),
        "earlyWindowControl = true\n  earlyWindowProvider = \"fmlearlywindow\"\n"
    );
    assert!(!dir.join("mods/rdi-early-display.jar").exists());
    clean_early_display(&dir).unwrap();
    std::fs::write(
        dir.join("rdi-local-pack.json"),
        r#"{"id":"x","name":"测试","mcVersion":"V211","modLoader":"neoforge","createdAt":1,"source":"Empty","extra":1}"#,
    )
    .unwrap();
    remember_offline_name(&dir, "Steve").unwrap();
    let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("rdi-local-pack.json")).unwrap()).unwrap();
    assert_eq!(
        (
            info["lastAccountMode"].as_str(),
            info["lastOfflineName"].as_str(),
            info["extra"].as_i64()
        ),
        (Some("Offline"), Some("Steve"), Some(1))
    );
    // Online play changes the mode and keeps the offline name, as Kotlin `LocalPackPlay.prepare`.
    remember_online(&dir).unwrap();
    let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("rdi-local-pack.json")).unwrap()).unwrap();
    assert_eq!(
        (info["lastAccountMode"].as_str(), info["lastOfflineName"].as_str()),
        (Some("Online"), Some("Steve"))
    );
    std::fs::remove_dir_all(dir).unwrap();
    assert!(is_window_jvm_arg("-Drdi.window.title=x") && is_window_jvm_arg("-Drdi.window.icon") && !is_window_jvm_arg("-Drdi.windows=1"));
}

#[test]
fn restart_keeps_the_room_connection_and_the_place_in_the_list() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let s = Sessions::default();
    let idle = Arc::new(AtomicUsize::new(0));
    let counter = idle.clone();
    s.set_rooms_idle(Arc::new(move || {
        counter.fetch_add(1, SeqCst);
    }));
    let first = s.admit("单机 - A", "local_a", false).unwrap().unwrap();
    let room = s.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    let last = s.admit("单机 - B", "local_b", false).unwrap().unwrap();
    assert!(s.views().iter().all(|v| !v.can_restart), "nothing to repeat yet");
    assert_eq!(s.begin_restart(&room).unwrap_err().to_string(), "这个游戏不能重新启动");
    assert_eq!(s.begin_restart("nope").unwrap_err().to_string(), "找不到这个游戏");
    let relaunch = Relaunch::Room { host_id: "h".into() };
    s.set_relaunch(&room, relaunch.clone());
    assert!(s.views()[1].can_restart);

    assert_eq!(s.begin_restart(&room).unwrap(), (relaunch.clone(), true));
    assert_eq!(s.begin_restart(&room).unwrap_err().to_string(), "这个游戏正在重新启动");
    let view = s.views()[1].clone();
    assert!(view.restarting && !view.can_restart);
    s.stop(&room, false).unwrap();
    s.finish_cancelled_preparation(&room);
    assert_eq!(idle.load(SeqCst), 0, "a room game being restarted keeps the connection");
    assert!(s.remove(&room).is_err(), "not while it restarts");
    // A failed restart leaves the old game ended; now no room game needs the connection.
    s.end_restart(&room);
    assert_eq!(idle.load(SeqCst), 1);
    assert!(s.views()[1].can_restart && !s.views()[1].restarting);

    assert_eq!(
        s.begin_restart(&room).unwrap(),
        (relaunch.clone(), false),
        "an ended game is not stopped again"
    );
    let new = s.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    s.set_relaunch(&new, relaunch);
    s.replace(&room, &new);
    let ids: Vec<String> = s.views().into_iter().map(|v| v.id).collect();
    assert_eq!(ids, [first.clone(), new.clone(), last.clone()], "the new game takes the old place");
    assert!(!s.contains(&room));
    assert_eq!(s.successor(&room).as_deref(), Some(new.as_str()));
    s.begin_restart(&new).unwrap();
    s.stop(&new, false).unwrap();
    s.finish_cancelled_preparation(&new);
    let newer = s.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    s.replace(&new, &newer);
    assert_eq!(
        s.successor(&room).as_deref(),
        Some(newer.as_str()),
        "a console on the first game follows twice"
    );
    assert_eq!(idle.load(SeqCst), 1);

    assert_eq!(s.remove(&first).unwrap_err().to_string(), "游戏还在运行，请先结束游戏");
    s.stop(&first, true).unwrap();
    s.finish_cancelled_preparation(&first);
    s.remove(&first).unwrap();
    assert!(!s.contains(&first));
    assert!(s.remove(&first).is_err());
}

#[test]
fn local_starts_remember_how_to_start_again() {
    let s = Sessions::default();
    let id = s.admit("单机 - A", "local_a", false).unwrap().unwrap();
    let relaunch = Relaunch::Local {
        version_id: "local_a".into(),
        name: "A".into(),
        mc_version: "1.21.1".into(),
        loader: "neoforge".into(),
        version_dir: PathBuf::from("versions/local_a"),
        nickname: "Steve".into(),
        online: true,
    };
    s.set_relaunch(&id, relaunch.clone());
    assert!(s.views()[0].started_at > 0);
    assert_eq!(s.begin_restart(&id).unwrap(), (relaunch, true));
}

#[test]
fn restart_waits_for_the_old_process() {
    let child = Mutex::new(sleeper());
    assert!(!restart::wait_exit(&child, std::time::Duration::from_millis(300)), "still running");
    child.lock().unwrap().kill().unwrap();
    assert!(restart::wait_exit(&child, std::time::Duration::from_secs(5)));
}

#[test]
fn mutations_are_atomic_and_blocked_versions_require_the_same_transaction() {
    use MutationKind::*;
    let sessions = Sessions::default();
    for kind in [Install, Upgrade, Repair, Remove, Content, World, SaveImport, Archive, Options] {
        let guard = sessions.reserve_pack_mutation(&["A", "a", "b"], kind).unwrap();
        assert!(sessions.admit("测试", "a", true).is_err());
        assert!(sessions.admit_room("测试", "B", true).is_err());
        assert!(sessions.reserve_pack_mutation(&["c", "a"], Options).is_err());
        assert!(sessions.reserve_pack_removal("c").is_ok());
        drop(guard);
    }
    let guard = sessions.reserve_pack_removal("a").unwrap();
    sessions.block_versions(&["A"], "tx", "中断").unwrap();
    drop(guard);
    assert!(sessions.block_versions(&["a"], "other", "冲突").is_err());
    sessions.clear_blocks("other");
    assert!(sessions.reserve_pack_removal("A").is_err());
    assert!(sessions.reserve_recovery(&["a"], "other").is_err());
    assert!(sessions.admit("测试", "a", true).is_err());
    let _guard = sessions.reserve_recovery(&["a"], "tx").unwrap();
    assert!(sessions.reserve_recovery(&["a"], "tx").is_err());
    sessions.clear_blocks("tx");
    drop(_guard);
    assert!(sessions.reserve_pack_removal("a").is_ok());
}

#[test]
fn invalid_running_games_freezes_writes_and_preserves_original() {
    let dir = crate::test_dir::TestDir::new("journal");
    let file = dir.join("running_games.json");
    for original in ["{", r#"{"schema":999,"games":[]}"#] {
        std::fs::write(&file, original).unwrap();
        let sessions = Sessions::default();
        sessions.set_journal(file.clone());
        assert_eq!(sessions.recover(), 0);
        sessions.persist();
        assert!(sessions.reserve_pack_removal("a").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }
}

#[test]
fn failed_attach_cannot_leave_live_game_unrecorded() {
    let d = crate::test_dir::TestDir::new("probe-play");
    let journal = d.join("running_games.json");
    recovery::write(&journal, &[]).unwrap();
    let first = Sessions::default();
    first.set_journal(journal.clone());
    let id = first.admit("probe", "v", false).unwrap().unwrap();
    first.begin_spawn(&id).unwrap();
    let intent = std::fs::read(&journal).unwrap();
    let second = Sessions::default();
    second.set_journal(journal.clone());
    let v = d.join("mc/versions");
    assert!(!crate::pack_install::tx::recover(&v, &second, None).message.is_empty());
    assert!(second.reserve_pack_mutation(&["v"], MutationKind::Upgrade).is_err());
    std::fs::create_dir(journal.with_extension("json.tmp")).unwrap();
    let child = sleeper();
    let pid = child.id();
    assert!(first.attach(&id, child, None).is_none());
    assert!(first.frozen());
    assert!(recovery::strict_identity(pid).unwrap().is_none());
    assert_eq!(std::fs::read(&journal).unwrap(), intent);
}

#[test]
#[ignore = "requires a JDK with source-file launch"]
fn java_process_holds_version_across_launcher_restart() {
    let d = crate::test_dir::TestDir::new("java-recovery");
    let journal = d.join("running_games.json");
    let source = d.join("WaitForPlayer.java");
    std::fs::write(
        &source,
        "class WaitForPlayer {public static void main(String[] args) throws Exception {Thread.sleep(2500);}}",
    )
    .unwrap();
    let first = Sessions::default();
    first.set_journal(journal.clone());
    let id = first.admit("test", "v", false).unwrap().unwrap();
    first.begin_spawn(&id).unwrap();
    let java = std::process::Command::new("java").arg(&source).spawn().unwrap();
    let child = first.attach(&id, java, None).unwrap();
    let second = Sessions::default();
    second.set_journal(journal.clone());
    assert_eq!(second.recover(), 1);
    assert!(second.reserve_pack_mutation(&["v"], MutationKind::Upgrade).is_err());
    assert!(child.lock().unwrap().wait().unwrap().success());
    for _ in 0..50 {
        if second.alive_count("v") == 0 && recovery::read_strict(&journal).unwrap().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(second.reserve_pack_mutation(&["v"], MutationKind::Upgrade).is_ok());
    assert!(recovery::read_strict(&journal).unwrap().is_empty());
}
