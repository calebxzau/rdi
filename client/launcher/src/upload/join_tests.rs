//! The rules of the join test and what it writes into the test folders.
use super::join::*;
use crate::test_dir::TestDir;
use std::time::{Duration, Instant};

const DONE: &str = "[Server thread/INFO] [minecraft/DedicatedServer]: Done (12.3s)! For help, type \"help\"";
const LOGIN: &str = "[Server thread/INFO] [minecraft/PlayerList]: RDITest[/127.0.0.1:50000] logged in with entity id 12 at (0.5, 64.0, 0.5)";

struct Run {
    join: Join,
    start: Instant,
    now: Instant,
}

impl Run {
    fn new() -> Self {
        let start = Instant::now();
        Self { join: Join::new(start), start, now: start }
    }
    fn after(&mut self, seconds: u64) -> Action {
        self.now += Duration::from_secs(seconds);
        self.join.tick(self.now)
    }
    fn server(&mut self, line: &str) {
        self.join.line(Peer::Server, line, self.now);
    }
    fn client(&mut self, line: &str) {
        self.join.line(Peer::Client, line, self.now);
    }
    fn started() -> Self {
        let mut run = Self::new();
        run.server(DONE);
        assert_eq!(run.after(0), Action::StartClient);
        run
    }
    /// In the world, the first code back.
    fn in_world() -> Self {
        let mut run = Self::started();
        run.server(LOGIN);
        let first = code(run.after(0));
        run.client(&chat(&first));
        run
    }
    fn failure(&mut self) -> String {
        assert_eq!(self.after(0), Action::Wait, "the processes get time to write their reports");
        match self.after(3) {
            Action::Failed(message) => message,
            other => panic!("{other:?}"),
        }
    }
}

fn code(action: Action) -> String {
    let Action::Send(command) = action else { panic!("{action:?}") };
    let json = command.strip_prefix("tellraw RDITest ").unwrap();
    serde_json::from_str::<serde_json::Value>(json).unwrap()["text"].as_str().unwrap().to_owned()
}

fn chat(code: &str) -> String {
    format!("[Render thread/INFO] [minecraft/ChatComponent]: [System] [CHAT] {code}")
}

#[test]
fn a_client_that_answers_for_thirty_seconds_passes() {
    let mut run = Run::new();
    assert_eq!(run.after(60), Action::Wait);
    assert_eq!(run.join.stage(), Stage::Server);
    run.server(DONE);
    assert_eq!(run.after(0), Action::StartClient);
    assert_eq!(run.after(90), Action::Wait, "the client starts once");
    run.server(LOGIN);
    assert_eq!(run.join.stage(), Stage::Enter);
    let first = code(run.after(0));
    assert_eq!(run.after(20), Action::Wait, "the world loads; one code is enough");
    run.client(&chat(&first));
    assert_eq!(run.join.stage(), Stage::Stay);
    assert_eq!(run.join.slowest(), Duration::from_secs(20));
    let mut codes = 0;
    for second in 1..=30 {
        match run.after(1) {
            Action::Wait => assert_ne!(second % 5, 0, "{second}"),
            action => {
                assert_eq!(second % 5, 0, "{second}");
                codes += 1;
                let back = code(action);
                run.client(&chat(&back));
            }
        }
    }
    assert_eq!(codes, 6);
    assert_eq!(run.after(0), Action::Passed);
    assert!(run.now - run.start < Duration::from_secs(240));
}

#[test]
fn the_last_code_must_come_back_too() {
    let mut run = Run::in_world();
    for _ in 0..5 {
        let back = code(run.after(5));
        run.client(&chat(&back));
    }
    let last = code(run.after(5));
    assert_eq!(run.after(119), Action::Wait);
    run.client(&chat(&last));
    assert_eq!(run.after(0), Action::Passed);
}

#[test]
fn a_hung_client_fails_though_it_stays_connected() {
    let mut run = Run::in_world();
    for _ in 0..6 {
        code(run.after(5));
    }
    // The oldest unanswered code was sent at 5s, the last at 30s.
    assert_eq!(run.after(94), Action::Wait);
    let Action::Failed(message) = run.after(1) else { panic!("expected timeout") };
    assert!(message.starts_with("进服125秒时客户端超过120秒没有回应"), "{message}");
}

#[test]
fn every_stage_has_its_time_limit() {
    let limit = |mut run: Run, seconds: u64| {
        let before = run.after(seconds - 1);
        assert!(!matches!(before, Action::Failed(_)), "{before:?}");
        let Action::Failed(message) = run.after(1) else { panic!() };
        message
    };
    assert_eq!(limit(Run::new(), 900), "测试服务器15分钟内没有启动完成");
    assert_eq!(limit(Run::started(), 900), "客户端15分钟内没有进入测试服务器，可能停在某个界面或加载卡住了");
    let mut entering = Run::started();
    entering.server(LOGIN);
    code(entering.after(0));
    assert_eq!(limit(entering, 180), "客户端进服后180秒没有回应，可能卡死了");
}

#[test]
fn a_refused_client_fails_with_the_reason() {
    let mut run = Run::started();
    run.server("[Server thread/INFO]: com.mojang.authlib.GameProfile@1[name=RDITest] (/127.0.0.1:5) lost connection: Incompatible client! Please use NeoForge 21.1.250");
    assert_eq!(run.failure(), "客户端与服务端断开连接：Incompatible client! Please use NeoForge 21.1.250");

    let mut run = Run::started();
    run.server("[Server thread/INFO]: GameProfile@1[name=RDITest] lost connection: Disconnected");
    run.client(&format!("[Render thread/WARN]: Client disconnected with reason: 未知键{}", "键".repeat(400)));
    assert_eq!(run.failure(), format!("客户端与服务端断开连接：未知键{}…", "键".repeat(297)));

    let mut run = Run::in_world();
    run.server("[Server thread/INFO]: RDITest lost connection: Disconnected");
    run.client("[Render thread/ERROR]: Received unknown remote registry entries from server");
    run.client("[Render thread/ERROR]: Registry entry (sihywtcamd:spider_spit) is missing from local registry (minecraft:sound_event)");
    run.client("[Render thread/ERROR]: Registry entry (minecraft:cobweb) is missing from local registry (minecraft:entity_type)");
    run.client("[Render thread/ERROR]: Registry remapping failed!");
    assert_eq!(run.failure(), "客户端缺少服务端的注册项：sihywtcamd:spider_spit, minecraft:cobweb");

    let mut run = Run::started();
    run.client("[Netty/ERROR] [ne.mi.ne.HandshakeHandler/FMLHANDSHAKE]: Missing registry data for impl connection:");
    run.client("\tminecraft:block: torchmaster:dreadlamp");
    run.client("\tminecraft:item: torchmaster:dreadlamp");
    run.client("[Netty/ERROR] [ne.mi.ne.HandshakeHandler/FMLHANDSHAKE]: Failed to load registry, closing connection.");
    assert_eq!(run.failure(), "客户端缺少服务端的注册项：torchmaster:dreadlamp, torchmaster:dreadlamp");

    let mut run = Run::started();
    run.client("[NETREGISTRY]: Channels [a:main] rejected their server side version number during listping");
    assert_eq!(run.after(3), Action::Wait, "only the server list's ping");
    run.server("[NETREGISTRY]: Channels [jei:channel,a:main] rejected their client side version number");
    run.server("[Server thread/INFO]: GameProfile@1[name=RDITest] lost connection: Disconnected");
    assert_eq!(run.failure(), "两端的网络channel不匹配：jei:channel,a:main");

    let mut run = Run::started();
    run.client("[Server Connector #1/ERROR]: Couldn't connect to server");
    assert_eq!(run.failure(), "客户端连接不上测试服务器");
}

#[test]
fn a_crash_or_an_exit_is_named_rather_than_the_disconnect_it_caused() {
    let mut run = Run::in_world();
    run.server("[Server thread/INFO]: RDITest lost connection: Disconnected");
    run.client("[Render thread/ERROR]: Preparing crash report with UUID 1");
    run.join.exited(Peer::Client, Some(-1), run.now);
    assert_eq!(run.failure(), "测试客户端崩溃");

    let mut run = Run::in_world();
    run.server("[Server thread/INFO]: RDITest lost connection: Disconnected");
    run.join.exited(Peer::Client, Some(-1073741819), run.now);
    assert_eq!(run.failure(), "测试客户端意外退出，退出代码-1073741819");

    let mut run = Run::new();
    run.server("---- Minecraft Crash Report ----");
    assert_eq!(run.failure(), "测试服务器崩溃");
}

#[test]
fn only_the_test_player_enters_and_only_its_own_code_counts() {
    let mut run = Run::started();
    run.server("Steve[/127.0.0.1:1] logged in with entity id 3 at (0, 0, 0)");
    assert_eq!(run.join.stage(), Stage::Client);
    run.server(LOGIN);
    code(run.after(0));
    run.client("[CHAT] rdi-join-0");
    assert_eq!(run.join.stage(), Stage::Enter);
}

#[test]
fn the_packs_server_properties_keep_their_other_values() {
    let dir = TestDir::new("rdi-join-properties");
    std::fs::write(dir.join("server.properties"), "#Minecraft\r\nmotd=x\r\nonline-mode=true\r\nlevel-type = skyblock\r\nserver-port: 1\r\n").unwrap();
    write_server_properties(&dir, 41234).unwrap();
    let text = std::fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(text.starts_with("#Minecraft\nmotd=x\nlevel-type = skyblock\nserver-ip=127.0.0.1\nserver-port=41234\nonline-mode=false\n"), "{text}");
    assert_eq!(text.matches("online-mode").count(), 1);
    assert_eq!(text.matches("server-port").count(), 1);
}

#[test]
fn the_client_settings_keep_screens_from_waiting() {
    let dir = TestDir::new("rdi-join-settings");
    std::fs::write(dir.join("options.txt"), "lang:zh_cn\nonboardAccessibility:true\n").unwrap();
    write_client_settings(&dir, "Fabric").unwrap();
    let options = std::fs::read_to_string(dir.join("options.txt")).unwrap();
    assert!(options.contains("lang:zh_cn") && options.contains("onboardAccessibility:false") && options.contains("chatVisibility:0"), "{options}");
    assert!(!dir.join("config").exists());

    write_client_settings(&dir, "neoforge").unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("config/neoforge-client.toml")).unwrap(), "showLoadWarnings = false\n");
    write_client_settings(&dir, "forge").unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("config/forge-client.toml")).unwrap(), "\n[client]\nshowLoadWarnings = false\n");

    let forge = dir.join("config/forge-client.toml");
    for (before, after) in [
        ("[client]\n\t#c\n\tshowLoadWarnings = true\n\tx = 1\n", "[client]\n\t#c\n\tshowLoadWarnings = false\n\tx = 1\n"),
        ("[client]\n\tx = 1\n", "[client]\nshowLoadWarnings = false\n\tx = 1\n"),
    ] {
        std::fs::write(&forge, before).unwrap();
        write_client_settings(&dir, "forge").unwrap();
        assert_eq!(std::fs::read_to_string(&forge).unwrap(), after);
    }
}

#[test]
fn reusing_a_server_still_needs_fresh_client_proofs() {
    let mut run = Run::new();
    run.join = Join::ready_server(run.now);
    assert_eq!(run.after(0), Action::StartClient);
    run.server(LOGIN);
    let first = code(run.after(0));
    run.client(&chat("previous-run"));
    assert_eq!(run.join.stage(), Stage::Enter);
    run.client(&chat(&first));
    assert_eq!(run.join.stage(), Stage::Stay);
    assert_ne!(run.after(1), Action::Passed);
}
