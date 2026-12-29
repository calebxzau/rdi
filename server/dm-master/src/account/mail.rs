use super::{
    Accounts, Error, Result, Service, ok,
    store::{Cloth, Registration, validate_qq},
    valid_oid,
};
use crate::model::Response;
use anyhow::{Context, ensure};
use axum::{
    Json,
    extract::{Path, State},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use dm_config::Imap;
use futures_util::TryStreamExt;
use mail_parser::{Message, MessageParser, PartType, decoders::html::html_to_text};
use ring::aead;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};
use std::{fmt::Debug, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_io_timeout::TimeoutStream;
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

pub(super) async fn start(service: Accounts, imap: Imap) -> anyhow::Result<()> {
    // A dedicated connection holds the advisory lock for the worker lifetime.
    let mut lock = PgConnection::connect_with(&service.pool.connect_options()).await?;
    let acquired: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended('rdi:qq-receiver',0))")
            .fetch_one(&mut lock)
            .await?;
    ensure!(acquired, "QQ mail receiver already running");
    tokio::spawn(async move {
        loop {
            if lock.ping().await.is_err() {
                tracing::error!("QQ receiver lost database lock, stopping collection");
                break;
            }
            if poll(&service, &imap).await.is_err() {
                // Transport and parser diagnostics may include mail content and credentials.
                tracing::warn!("QQ collection failed, unread messages will be retried");
            }
            tokio::time::sleep(imap.poll_interval()).await;
        }
    });
    Ok(())
}

// DNS, TCP and TLS share the connection deadline. After that, time only
// stalled socket operations, so long batches and database work can finish.
async fn timed_stream<T: AsyncRead + AsyncWrite>(
    imap: &Imap,
    connect: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<Pin<Box<TimeoutStream<T>>>> {
    let deadline = Duration::from_millis(imap.connection_timeout_millis.into());
    let stream = tokio::time::timeout(deadline, connect)
        .await
        .context("QQ IMAP connection timed out")??;
    let mut stream = TimeoutStream::new(stream);
    let timeout = Duration::from_millis(imap.timeout_millis.into());
    stream.set_read_timeout(Some(timeout));
    stream.set_write_timeout(Some(timeout));
    Ok(Box::pin(stream))
}

async fn poll(service: &Service, imap: &Imap) -> anyhow::Result<()> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)] // This crate intentionally uses the ring provider.
    let tls = ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let stream = timed_stream(imap, async {
        let socket = TcpStream::connect((imap.host.as_str(), imap.port)).await?;
        let name = ServerName::try_from(imap.host.clone())?;
        Ok(TlsConnector::from(Arc::new(tls))
            .connect(name, socket)
            .await?)
    })
    .await?;
    let mut client = async_imap::Client::new(stream);
    client
        .read_response()
        .await?
        .context("missing IMAP greeting")?;
    let mut session = client
        .login(&imap.username, &imap.password)
        .await
        .map_err(|_| anyhow::anyhow!("IMAP authentication failed"))?;
    collect(service, &imap.mailbox(), &imap.folder, &mut session).await?;
    session.logout().await?;
    Ok(())
}

async fn collect<T: AsyncRead + AsyncWrite + Debug + Unpin + Send>(
    service: &Service,
    mailbox: &str,
    folder: &str,
    session: &mut async_imap::Session<T>,
) -> anyhow::Result<()> {
    let validity = session
        .select(folder)
        .await?
        .uid_validity
        .filter(|n| *n > 0)
        .context("missing UIDVALIDITY")?;
    let mut uids: Vec<_> = session
        .uid_search("UNSEEN SUBJECT \"rdi-opr-\"")
        .await?
        .into_iter()
        .collect();
    uids.sort_unstable();
    for uid in uids {
        let messages: Vec<_> = session
            .uid_fetch(uid.to_string(), "(UID RFC822.SIZE BODY.PEEK[]<0.65537>)")
            .await?
            .try_collect()
            .await?;
        let Some(message) = messages.iter().find(|msg| msg.uid == Some(uid)) else {
            continue;
        };
        let raw = message.body().context("missing IMAP body")?;
        let Some(mail) = MessageParser::default().parse(raw) else {
            continue;
        };
        let Some(id) = receipt_id(&mail) else {
            continue;
        };
        let progress = service.receipts.track(&id);
        progress.processing();
        let op = if message.size == Some(raw.len() as u32) && raw.len() <= 65536 {
            operation(&mail)
        } else {
            Err("邮件内容过长或不完整".into())
        };
        if service
            .process_mail(&id, mailbox, validity, uid, op, &progress)
            .await
            .is_err()
        {
            tracing::error!(uid, validity, "QQ operation not committed");
            continue;
        }
        // The fetch stream does not surface a tagged NO for STORE.
        session
            .run_command_and_check_ok(format!("UID STORE {uid} +FLAGS.SILENT (\\Seen)"))
            .await?;
    }
    Ok(())
}

fn receipt_id(mail: &Message<'_>) -> Option<String> {
    let id = mail
        .subject()?
        .trim()
        .strip_prefix("rdi-opr-")?
        .trim()
        .to_ascii_lowercase();
    valid_oid(&id).then_some(id)
}

const INVALID_SENDER: &str = "QQ邮箱发件地址无效或与回信路径不一致";

fn check_sender(mail: &Message<'_>, op: &Operation) -> std::result::Result<(), String> {
    let target = match op {
        Operation::Register(req) => &req.qq,
        Operation::Reset { qq, .. } => qq,
    };
    if mail.header_values("From").count() != 1 || mail.header_values("Return-Path").count() > 1 {
        return Err(INVALID_SENDER.into());
    }
    let Some([from]) = mail.from().and_then(|from| from.as_list()) else {
        return Err(INVALID_SENDER.into());
    };
    let address = from.address().ok_or(INVALID_SENDER)?;
    if validate_qq(target).is_err() {
        return Err("QQ号格式不正确".into());
    }
    if !address.eq_ignore_ascii_case(&format!("{target}@qq.com")) {
        // Only echo a single printable address in the receipt.
        if address.len() > 254 || !address.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(INVALID_SENDER.into());
        }
        return Err(format!("没有在发件地址{address}中找到用户qq号{target}"));
    }
    if let Some(path) = mail.header("Return-Path")
        && !path
            .as_text()
            .ok_or(INVALID_SENDER)?
            .trim_matches(['<', '>'])
            .eq_ignore_ascii_case(address)
    {
        return Err(INVALID_SENDER.into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "opr", content = "data")]
enum Operation {
    #[serde(rename = "register")]
    Register(Registration),
    #[serde(rename = "resetPwd")]
    Reset {
        qq: String,
        #[serde(rename = "newPwd")]
        pwd: String,
    },
}

fn decode(encoded: &str) -> Option<Operation> {
    // The launcher mail format uses its own fixed key. Account encryption uses the database key.
    let mut data = STANDARD.decode(encoded).ok()?;
    if data.len() < 12 + aead::AES_256_GCM.tag_len() {
        return None;
    }
    let nonce = aead::Nonce::assume_unique_for_key(data[..12].try_into().ok()?);
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &Sha256::digest(b"rdiRDIrdi")).ok()?;
    let plain = aead::LessSafeKey::new(key)
        .open_in_place(nonce, aead::Aad::empty(), &mut data[12..])
        .ok()?;
    serde_json::from_slice(plain).ok()
}

fn operation(mail: &Message<'_>) -> std::result::Result<Operation, String> {
    let mut code = None;
    for part in mail.text_bodies().chain(mail.html_bodies()) {
        if part.is_encoding_problem {
            return Err("邮件编码错误".into());
        }
        let text = match &part.body {
            PartType::Text(text) => text.to_string(),
            PartType::Html(html) => html_to_text(html),
            _ => continue,
        };
        let mut candidate = String::new();
        for line in text.lines() {
            let line = line.trim().trim_matches(['"', '\'', '>', '|']);
            if line.is_empty() {
                continue;
            }
            if !line.bytes().all(|c| {
                c.is_ascii_alphanumeric() || b"+/=".contains(&c) || c.is_ascii_whitespace()
            }) {
                if !candidate.is_empty() {
                    break;
                }
                continue;
            }
            candidate.extend(line.chars().filter(|c| !c.is_ascii_whitespace()));
        }
        if candidate.len() < 40 {
            continue;
        }
        if code.as_ref().is_some_and(|prev| prev != &candidate) {
            return Err("邮件包含多个操作码".into());
        }
        code = Some(candidate);
    }
    let op = code.as_deref().and_then(decode).ok_or("无效的操作内容")?;
    check_sender(mail, &op)?;
    Ok(op)
}

impl Service {
    async fn process_mail(
        &self,
        id: &str,
        mailbox: &str,
        validity: u32,
        uid: u32,
        op: std::result::Result<Operation, String>,
        progress: &super::receipts::Subscription,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO public.receipt(receipt_id,mailbox,uidvalidity,imap_uid,status)
            VALUES($1,$2,$3,$4,'processing') ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(mailbox)
        .bind(i64::from(validity))
        .bind(i64::from(uid))
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT receipt_id,status FROM public.receipt WHERE receipt_id=$1 OR (mailbox=$2 AND uidvalidity=$3 AND imap_uid=$4)")
                .bind(id).bind(mailbox).bind(i64::from(validity)).bind(i64::from(uid)).fetch_all(&mut *tx).await?;
            ensure!(
                rows.len() == 1
                    && rows[0].0 == id
                    && matches!(rows[0].1.as_str(), "success" | "failed"),
                "receipt identity conflict or incomplete processing"
            );
            tx.commit().await?;
            return Ok(());
        }
        let outcome = |result: Result<()>, success: &str| -> anyhow::Result<_> {
            match result {
                Ok(()) => Ok(("success", String::from(success))),
                Err(Error::Invalid(message) | Error::Missing(message)) => {
                    Ok(("failed", message.to_owned()))
                }
                Err(_) => anyhow::bail!("temporary account failure"),
            }
        };
        let (operation, (status, msg)) = match op {
            Ok(Operation::Register(req)) => (
                "register",
                outcome(
                    self.register(&mut tx, &req, None, &Cloth::default()).await,
                    "注册完成",
                )?,
            ),
            Ok(Operation::Reset { qq, pwd }) => (
                "resetPwd",
                outcome(
                    self.reset(&mut tx, Some(&qq), None, &pwd).await,
                    "密码重置完成",
                )?,
            ),
            Err(msg) => ("invalid", ("failed", msg)),
        };
        sqlx::query("UPDATE public.receipt SET operation=$1,status=$2,msg=$3,finished_at=now(),expires_at=now()+interval '30 days' WHERE receipt_id=$4")
            .bind(operation).bind(status).bind(&msg).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        progress.finish(status, &msg);
        Ok(())
    }
}

pub(super) async fn receipt(
    State(service): State<Accounts>,
    Path(id): Path<String>,
) -> Result<Json<Response<String>>> {
    let id = id.to_ascii_lowercase();
    if !valid_oid(&id) {
        return Err(Error::Invalid("回执ID格式错误"));
    }
    let msg = sqlx::query_scalar("SELECT msg FROM public.receipt WHERE receipt_id=$1 AND msg IS NOT NULL AND (expires_at IS NULL OR expires_at > now())")
        .bind(id).fetch_optional(&service.pool).await?.ok_or(Error::Missing("无此回执"))?;
    Ok(ok(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    // Kotlin-compatible launcher's encrypted register request. No real credentials.
    const CODE: &str = "a0ZkUN7Lhn56rWd3mCak1MTOyf/mxqrFgWLiL67A4SimyCubZv3md1Xj5ADaeMXMqBWmafYk+LLGV0K4yIXrHASHLeLvvfqqyNiFnjwe3EYIiHtiuCF5zk0C2RaV1rGWs9WINDbyjMLs4RbgyCK1iLOF";
    const ID: &str = "6650a1b2c3d4e5f601234567";

    fn mail(from: &str, body: &str) -> String {
        format!("From: Player <{from}>\r\nSubject: rdi-opr-{ID}\r\nMIME-Version: 1.0\r\n{body}\r\n")
    }

    #[test]
    fn qq_sender_and_mime_encodings() {
        let quoted = CODE.replace("=", "=3D");
        let bodies = [
            format!(
                "Content-Type: text/plain; charset=UTF-8\r\n\r\n{}\r\n{}",
                &CODE[..60],
                &CODE[60..]
            ),
            format!(
                "Content-Type: text/html; charset=gb18030\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n<div>{quoted}</div>"
            ),
            format!(
                "Content-Type: text/plain; charset=GBK\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
                STANDARD.encode(CODE)
            ),
            format!(
                "Content-Type: multipart/alternative; boundary=part\r\n\r\n--part\r\nContent-Type: text/plain\r\n\r\n{CODE}\r\n--part\r\nContent-Type: text/html\r\n\r\n<div>{CODE}</div>\r\n--part--"
            ),
        ];
        for body in bodies {
            let raw = mail("12345@qq.com", &body);
            let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
            assert_eq!(receipt_id(&parsed).as_deref(), Some(ID));
            let Operation::Register(req) = operation(&parsed).unwrap() else {
                panic!("wrong operation")
            };
            assert_eq!(req.name, "玩家_01");
            assert_eq!(req.qq, "12345");
        }
        for address in [
            "12346@qq.com",
            "12345@qq.com.example",
            "other@example.test",
            "abc@qq.com",
        ] {
            let raw = mail(address, &format!("\r\n{CODE}"));
            let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
            assert!(operation(&parsed).is_err());
        }
        for header in [
            "From: Other <99999@qq.com>",
            "Return-Path: <other@example.test>",
        ] {
            let raw = mail("12345@qq.com", &format!("{header}\r\n\r\n{CODE}"));
            let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
            assert!(operation(&parsed).is_err());
        }
    }

    #[test]
    fn sender_errors_identify_the_address_and_requested_qq() {
        let raw = mail(
            "abc@qq.com",
            &format!("Return-Path: <12345@qq.com>\r\n\r\n{CODE}"),
        );
        let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
        assert_eq!(
            operation(&parsed).err().unwrap(),
            "没有在发件地址abc@qq.com中找到用户qq号12345"
        );

        let reset = Operation::Reset {
            qq: "67890".into(),
            pwd: "secret".into(),
        };
        for address in ["alias@foxmail.com", "12345@qq.com", "abc67890@qq.com"] {
            let raw = mail(address, "\r\n");
            let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
            assert_eq!(
                check_sender(&parsed, &reset).unwrap_err(),
                format!("没有在发件地址{address}中找到用户qq号67890")
            );
        }
        let raw = mail("67890@qq.com", "Return-Path: <other@qq.com>\r\n\r\n");
        let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
        assert_eq!(check_sender(&parsed, &reset).unwrap_err(), INVALID_SENDER);
    }

    fn test_imap() -> Imap {
        Imap {
            host: "imap.qq.com".into(),
            port: 993,
            username: "test@qq.com".into(),
            password: "test".into(),
            folder: "INBOX".into(),
            connection_timeout_millis: 300,
            timeout_millis: 100,
            poll_interval_seconds: 2,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn connection_and_socket_have_independent_timeouts() {
        use std::{future::pending, io::ErrorKind};
        use tokio::{
            io::{AsyncReadExt, DuplexStream},
            time::Instant,
        };

        let imap = test_imap();
        let start = Instant::now();
        let error = timed_stream::<DuplexStream>(&imap, pending())
            .await
            .unwrap_err();
        assert!(error.is::<tokio::time::error::Elapsed>());
        assert!((300..=301).contains(&start.elapsed().as_millis()));

        let (client, mut server) = tokio::io::duplex(16);
        let mut stream = timed_stream(&imap, async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(client)
        })
        .await
        .unwrap();
        // A slow response can take more than one timeout if each read makes progress.
        let writer = tokio::spawn(async move {
            for part in [b"abc", b"def", b"ghi"] {
                tokio::time::sleep(Duration::from_millis(75)).await;
                server.write_all(part).await.unwrap();
            }
            server
        });
        let mut bytes = [0; 9];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"abcdefghi");
        let _server = writer.await.unwrap();
        let start = Instant::now();
        assert_eq!(
            stream.read_u8().await.unwrap_err().kind(),
            ErrorKind::TimedOut
        );
        assert!((100..=101).contains(&start.elapsed().as_millis()));
        let start = Instant::now();
        assert_eq!(
            stream.write_all(&[0; 32]).await.unwrap_err().kind(),
            ErrorKind::TimedOut
        );
        assert!((100..=101).contains(&start.elapsed().as_millis()));
    }

    async fn imap_mock(service: &Service, seen: bool) -> anyhow::Result<()> {
        let (client, server) = tokio::io::duplex(8192);
        let task = tokio::spawn(async move {
            let mut socket = BufReader::new(server);
            let mut request = String::new();
            let raw = mail("12345@qq.com", &format!("\r\n{CODE}"));
            let length = raw.len();
            for (command, data) in [
                ("LOGIN", String::new()),
                (
                    "SELECT",
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 20] mailbox\r\n".into(),
                ),
                ("UID SEARCH", "* SEARCH 34\r\n".into()),
                (
                    "UID FETCH 34 (UID RFC822.SIZE BODY.PEEK[]",
                    format!(
                        "* 1 FETCH (UID 34 RFC822.SIZE {length} BODY[]<0> {{{length}}}\r\n{raw})\r\n"
                    ),
                ),
                ("UID STORE 34 +FLAGS.SILENT (\\Seen)", String::new()),
            ] {
                request.clear();
                socket.read_line(&mut request).await.unwrap();
                assert!(request.contains(command), "wrong IMAP command");
                let tag = request.split_whitespace().next().unwrap();
                let result = if command.starts_with("UID STORE") && !seen {
                    "NO"
                } else {
                    "OK"
                };
                socket
                    .write_all(format!("{data}{tag} {result} done\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let stream = timed_stream(&test_imap(), async { Ok(client) }).await?;
        let mut session = async_imap::Client::new(stream)
            .login("mock", "test")
            .await
            .map_err(|_| anyhow::anyhow!("login"))?;
        let result = collect(service, "mock/INBOX", "INBOX", &mut session).await;
        task.await?;
        result
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires isolated PostgreSQL"]
    async fn receipt_events_follow_commit_and_replay(pool: sqlx::PgPool) {
        use axum::{body::Body, http::Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let service = super::super::tests::service(pool).await;
        let router = super::super::router(service.clone());
        let open = || {
            router.clone().oneshot(
                Request::builder()
                    .uri(format!("/receipt/{ID}/events"))
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        async fn frame(body: &mut Body) -> String {
            let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_data()
                .unwrap();
            String::from_utf8(frame.to_vec()).unwrap()
        }
        let mut body = open().await.unwrap().into_body();
        assert!(frame(&mut body).await.contains("event: receiving"));
        let work = service.receipts.track(ID);
        work.processing();
        assert!(frame(&mut body).await.contains("event: processing"));
        service
            .process_mail(
                ID,
                "mock/INBOX",
                20,
                34,
                Err("无效的操作内容".into()),
                &work,
            )
            .await
            .unwrap();
        drop(work);
        let result = frame(&mut body).await;
        assert!(result.contains("event: failed") && result.contains("无效的操作内容"));
        assert!(body.frame().await.is_none());
        let mut replay = open().await.unwrap().into_body();
        assert_eq!(frame(&mut replay).await, result);
        assert!(replay.frame().await.is_none());
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires isolated PostgreSQL"]
    async fn mail_retries_and_expiration(pool: sqlx::PgPool) {
        let service = super::super::tests::service(pool).await;
        sqlx::query("UPDATE account SET qq='12349' WHERE qq='12345'")
            .execute(&service.pool)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE receipt ADD CONSTRAINT test_rollback CHECK (status <> 'success')")
            .execute(&service.pool)
            .await
            .unwrap();
        let register = || {
            Ok(Operation::Register(Registration {
                name: "Player_1".into(),
                qq: "12345".into(),
                pwd: "new-pass".into(),
            }))
        };
        assert!(
            service
                .process_mail(
                    ID,
                    "mock/INBOX",
                    20,
                    34,
                    register(),
                    &service.receipts.track(ID)
                )
                .await
                .is_err()
        );
        let count: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM account WHERE qq='12345') + (SELECT count(*) FROM receipt)")
            .fetch_one(&service.pool).await.unwrap();
        assert_eq!(count, 0);
        sqlx::query("ALTER TABLE receipt DROP CONSTRAINT test_rollback")
            .execute(&service.pool)
            .await
            .unwrap();
        assert!(imap_mock(&service, false).await.is_err());
        let row: (String, String) =
            sqlx::query_as("SELECT status,msg FROM receipt WHERE receipt_id=$1")
                .bind(ID)
                .fetch_one(&service.pool)
                .await
                .unwrap();
        assert_eq!(row, ("success".into(), "注册完成".into()));
        imap_mock(&service, true).await.unwrap();
        let other_id = "6650a1b2c3d4e5f601234568";
        let op = |pwd: &str| {
            Ok(Operation::Reset {
                qq: "12345".into(),
                pwd: pwd.into(),
            })
        };
        service
            .process_mail(
                other_id,
                "mock/INBOX",
                20,
                35,
                op("new-only"),
                &service.receipts.track(other_id),
            )
            .await
            .unwrap();
        service
            .process_mail(
                other_id,
                "mock/INBOX",
                21,
                35,
                op("must-not-apply"),
                &service.receipts.track(other_id),
            )
            .await
            .unwrap();
        assert!(
            service
                .process_mail(
                    other_id,
                    "mock/INBOX",
                    20,
                    34,
                    op("must-not-apply"),
                    &service.receipts.track(other_id)
                )
                .await
                .is_err()
        );
        let (id, pwd): (uuid::Uuid, String) =
            sqlx::query_as("SELECT id,pwd FROM account WHERE qq='12345'")
                .fetch_one(&service.pool)
                .await
                .unwrap();
        assert!(service.matches_password(id, &pwd, "new-only").unwrap());
        sqlx::query("UPDATE receipt SET expires_at=now()-interval '30 days'")
            .execute(&service.pool)
            .await
            .unwrap();
        service.cleanup().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM receipt WHERE msg IS NULL")
            .fetch_one(&service.pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
        service
            .process_mail(
                other_id,
                "mock/INBOX",
                20,
                35,
                op("must-not-apply"),
                &service.receipts.track(other_id),
            )
            .await
            .unwrap();
        let encrypted: String = sqlx::query_scalar("SELECT pwd FROM account WHERE id=$1")
            .bind(id)
            .fetch_one(&service.pool)
            .await
            .unwrap();
        assert_eq!(encrypted, pwd);
    }
}
