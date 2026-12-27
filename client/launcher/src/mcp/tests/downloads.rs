use super::{Live, temp};
use crate::{
    content_store::{Reporter, Request, Store},
    digests::{Algorithm, Digest},
    download::{Downloader, Source},
    tasks::mods::Batch,
};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Exercise both HTTP connections: a slow content source and the actual MCP task_get
/// endpoint. Hold the second half until the client observes two idle samples.
#[test]
fn task_get_reports_download_every_second_even_when_stalled() -> anyhow::Result<()> {
    let live = Live::start();
    let tasks = &live.controller.context.tasks;
    let listener = live
        .runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    let url = format!("http://{}/sample.jar?hidden=secret", listener.local_addr()?);
    let (release, remaining) = tokio::sync::oneshot::channel();
    let server = live.runtime.spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut request = vec![0; 4096];
        socket.read(&mut request).await?;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8192\r\nConnection: close\r\n\r\n")
            .await?;
        socket.write_all(&[5; 4096]).await?;
        remaining.await?;
        socket.write_all(&[5; 4096]).await?;
        Ok::<_, anyhow::Error>(())
    });
    let dir = temp();
    let store = Store {
        root: dir.join("dlc"),
        downloader: Downloader {
            http: live.http.clone(),
        },
    };
    let request = Request {
        id: "sample".into(),
        relative_path: "mods/sample.jar".into(),
        size: Some(8192),
        digests: vec![Digest::new(
            Algorithm::Sha1,
            &rdi_update_format::sha1_hex(&[5; 8192]),
        )?],
        sources: vec![Source {
            url,
            ..Default::default()
        }],
    };
    let game = dir.join("game");
    let handle = live.runtime.handle().clone();
    let id = tasks.submit_steps(
        live.runtime.handle(),
        "单人世界测试".into(),
        "test".into(),
        &["准备隔离实例", "进入单人世界", "确认连续响应"],
        move |ctx| {
            ctx.step(0);
            let batch = Batch::new(1);
            batch.phase("下载并校验平台文件");
            let files = [request];
            let work = store.materialize_batch(&files, &game, &ctx.cancel, Reporter::Batch(&batch));
            handle.block_on(async {
                tokio::time::timeout(Duration::from_secs(12), batch.watch_files(&ctx, work)).await
            })??;
            ctx.step(1);
            Ok(())
        },
    );
    let read = |after| live.wire("task_get", json!({"id": id, "after_event": after}), false);
    // Step start and initial download report precede the periodic samples.
    let first = read(0);
    let initial = if first.contains("after_event=1.") {
        read(1)
    } else {
        first
    };
    assert!(
        initial.contains("after_event=2.") && initial.contains("0/1"),
        "{initial}"
    );
    let mut cursor = 2;
    let start = Instant::now();
    for sample in 1..=3 {
        let message = read(cursor);
        cursor += 1;
        println!("{:?} {message}", start.elapsed());
        assert!(
            message.contains(&format!("after_event={cursor}")),
            "{message}"
        );
        assert!(
            message.contains("4.0KB") && message.contains("0/1"),
            "{message}"
        );
        assert!(!message.contains("secret"), "{message}");
        let snapshot = tasks.snapshot(&id).unwrap();
        assert_eq!(snapshot["rows"].as_array().unwrap().len(), 4);
        assert_eq!(snapshot["rows"][1]["status"], 1);
        assert_eq!(snapshot["rows"][1]["fraction"], 0.5);
        assert!(message.contains("50%"), "{message}");
        if sample == 1 {
            assert!(message.contains("KB/s"), "{message}");
        } else {
            assert!(
                message.contains("0B/s") && message.contains("秒未接收数据"),
                "{message}"
            );
        }
    }
    assert!((Duration::from_millis(2600)..Duration::from_millis(4600)).contains(&start.elapsed()));
    release.send(()).unwrap();
    live.runtime.block_on(server)??;
    let deadline = Instant::now() + Duration::from_secs(5);
    while tasks.running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let result = read(cursor);
    assert!(
        result.contains("done") && !result.contains("0B/s"),
        "{result}"
    );
    assert_eq!(
        std::fs::read(dir.join("game/mods/sample.jar"))?,
        vec![5; 8192]
    );
    Ok(())
}
