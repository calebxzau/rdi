use super::*;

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

#[test]
fn offline_accounts_match_java_name_uuids() {
    // UUID.nameUUIDFromBytes("OfflinePlayer:Steve") in Java.
    assert_eq!(offline_account(" Steve ").unwrap().uuid, "5627dd98-e6be-3c21-b8a8-e92344183641");
    let a = offline_account("玩家_1").unwrap();
    assert_eq!((a.access_token.as_str(), a.user_type.as_str()), ("0", "legacy"));
    assert_eq!(offline_account("").err().unwrap().to_string(), "请输入游戏昵称");
    assert_eq!(offline_account("a b").err().unwrap().to_string(), "游戏昵称不能包含空格");
    assert_eq!(offline_account("12345678901234567").err().unwrap().to_string(), "游戏昵称最多16个字符");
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
    assert_eq!(s.alive_count("local_a"), 0);
    let views = s.views();
    assert_eq!(views[0].exit_message.as_deref(), Some("已停止"));
    assert_eq!(views[1].exit_message.as_deref(), Some("已强制结束"));
    assert!(s.stop("missing", false).is_err());
}

#[test]
fn stop_kills_a_running_process_and_attach_after_stop_kills_it_too() {
    let s = Sessions::default();
    let sleeper = || {
        if cfg!(windows) {
            std::process::Command::new("cmd").args(["/c", "ping -n 30 127.0.0.1 >NUL"]).spawn().unwrap()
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

fn sleeper() -> std::process::Child {
    if cfg!(windows) {
        std::process::Command::new("cmd").args(["/c", "ping -n 30 127.0.0.1 >NUL"]).spawn().unwrap()
    } else {
        std::process::Command::new("sleep").arg("30").spawn().unwrap()
    }
}

/// The same process, without the Java image check (the test processes are not Java).
fn same_process(entry: &recovery::Entry) -> bool {
    recovery::identity(entry.pid).is_some_and(|(started, _)| started == entry.started_at)
}

#[test]
fn running_games_are_recorded_recovered_and_stopped() {
    let dir = std::env::temp_dir().join(format!("rdi-recovery-{}", uuid::Uuid::now_v7()));
    let journal = dir.join("running_games.json");
    let first = Sessions::default();
    first.set_journal(journal.clone());
    let room = first.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    let child = first.attach(&room, sleeper(), Some(55668)).unwrap();
    let local = first.admit("单机 - A", "local_a", false).unwrap().unwrap();
    let local_child = first.attach(&local, sleeper(), Some(1)).unwrap();
    let recorded = recovery::read(&journal).unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!((recorded[0].room, recorded[0].room_port), (true, Some(55668)));
    assert_eq!((recorded[1].room, recorded[1].room_port), (false, None), "a local game has no room port");

    // A launcher started after a crash: the old store is gone, the processes still run.
    let second = Sessions::default();
    second.set_journal(journal.clone());
    assert_eq!(second.recover_matching(same_process), 2);
    assert_eq!(second.recover_matching(same_process), 0, "already in the list");
    let views = second.views();
    assert!(views.iter().all(|v| v.running && !v.preparing));
    assert_eq!(second.alive_count("pack_1"), 1);
    assert_eq!(second.recovered_room_port(), Some(55668));
    assert!(second.lines(&room)[0].starts_with("[RDI] 已恢复对此游戏的管理"));
    assert!(second.admit_room("游玩 房间", "pack_1", false).unwrap().is_none(), "a recovered game counts as running");

    second.stop(&room, true).unwrap();
    assert!(child.lock().unwrap().wait().is_ok());
    assert_eq!(recovery::read(&journal).unwrap().len(), 1);
    assert_eq!(second.recovered_room_port(), None);
    second.stop(&local, true).unwrap();
    // Reap it, or on Unix it stays a zombie with the same pid and start time and still matches.
    assert!(local_child.lock().unwrap().wait().is_ok());
    assert!(recovery::read(&journal).unwrap().is_empty());
    first.stop_all(true);

    // Nothing matches any more: the next launcher finds nothing and keeps the file empty.
    let third = Sessions::default();
    third.set_journal(journal.clone());
    recovery::write(&journal, &recorded).unwrap();
    assert_eq!(third.recover_matching(same_process), 0);
    assert!(recovery::read(&journal).unwrap().is_empty());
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
    std::fs::write(dir.join("config/fml.toml"), "earlyWindowControl = true\n  earlyWindowProvider = \"rdiearlywindow\"\n").unwrap();
    std::fs::write(dir.join("mods/rdi-early-display.jar"), b"x").unwrap();
    clean_early_display(&dir).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("config/fml.toml")).unwrap(), "earlyWindowControl = true\n  earlyWindowProvider = \"fmlearlywindow\"\n");
    assert!(!dir.join("mods/rdi-early-display.jar").exists());
    clean_early_display(&dir).unwrap();
    std::fs::write(dir.join("rdi-local-pack.json"), r#"{"id":"x","name":"测试","mcVersion":"V211","modLoader":"neoforge","createdAt":1,"source":"Empty","extra":1}"#).unwrap();
    remember_offline_name(&dir, "Steve").unwrap();
    let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("rdi-local-pack.json")).unwrap()).unwrap();
    assert_eq!((info["lastAccountMode"].as_str(), info["lastOfflineName"].as_str(), info["extra"].as_i64()), (Some("Offline"), Some("Steve"), Some(1)));
    // Online play changes the mode and keeps the offline name, as Kotlin `LocalPackPlay.prepare`.
    remember_online(&dir).unwrap();
    let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("rdi-local-pack.json")).unwrap()).unwrap();
    assert_eq!((info["lastAccountMode"].as_str(), info["lastOfflineName"].as_str()), (Some("Online"), Some("Steve")));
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
    assert_eq!(idle.load(SeqCst), 0, "a room game being restarted keeps the connection");
    assert!(s.remove(&room).is_err(), "not while it restarts");
    // A failed restart leaves the old game ended; now no room game needs the connection.
    s.end_restart(&room);
    assert_eq!(idle.load(SeqCst), 1);
    assert!(s.views()[1].can_restart && !s.views()[1].restarting);

    assert_eq!(s.begin_restart(&room).unwrap(), (relaunch.clone(), false), "an ended game is not stopped again");
    let new = s.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    s.set_relaunch(&new, relaunch);
    s.replace(&room, &new);
    let ids: Vec<String> = s.views().into_iter().map(|v| v.id).collect();
    assert_eq!(ids, [first.clone(), new.clone(), last.clone()], "the new game takes the old place");
    assert!(!s.contains(&room));
    assert_eq!(s.successor(&room).as_deref(), Some(new.as_str()));
    s.begin_restart(&new).unwrap();
    s.stop(&new, false).unwrap();
    let newer = s.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    s.replace(&new, &newer);
    assert_eq!(s.successor(&room).as_deref(), Some(newer.as_str()), "a console on the first game follows twice");
    assert_eq!(idle.load(SeqCst), 1);

    assert_eq!(s.remove(&first).unwrap_err().to_string(), "游戏还在运行，请先结束游戏");
    s.stop(&first, true).unwrap();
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
