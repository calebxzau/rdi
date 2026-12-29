use super::{ServerApi, Session, connection_error, decode};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use uuid::Uuid;

const RENEW_BEFORE: Duration = Duration::from_secs(300);
pub(crate) const INVALID_PASSWORD: &str = "账号或密码错误";

#[derive(Default)]
pub(super) struct Auth {
    token: RwLock<Option<Token>>,
    renewal: Mutex<()>,
}

#[derive(Clone, Default)]
pub(crate) struct Profile {
    pub name: String,
    pub qq: String,
    pub msid: Option<String>,
    pub cloth: Option<crate::api::model::Cloth>,
}

struct Token {
    profile: Profile,
    uuid: Uuid,
    legacy_oid: String,
    jwt: String,
    deadline: Instant,
    retry_at: Instant,
    failures: u32,
    needs_password: bool,
    rejected: bool,
    store: Option<crate::credentials::Store>,
}

// These claims only schedule renewal. The server verifies the signature and expiry.
fn login_deadline(session: &Session, jwt: &str, started: Instant) -> Result<Instant> {
    #[derive(serde::Deserialize)]
    struct Times {
        iat: u64,
        exp: u64,
    }

    const INVALID: &str = "登录凭据格式错误";
    let mut parts = jwt.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        anyhow::bail!(INVALID);
    };
    ensure!(!header.is_empty() && !signature.is_empty(), INVALID);
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| anyhow::anyhow!(INVALID))?;
    let Times { iat, exp } = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!(INVALID))?;
    let expires_at = session.account["expiresAt"].as_u64().context("登录凭据缺少到期时间")?;
    ensure!(expires_at == exp, "登录凭据到期时间不一致");
    let seconds = exp.checked_sub(iat).filter(|s| (1..=3600).contains(s))
        .context("登录凭据有效期异常")?;
    let deadline = started + Duration::from_secs(seconds);
    ensure!(deadline > Instant::now(), "登录凭据已过期，请重新登录");
    Ok(deadline)
}

impl Token {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn usable(&self) -> bool {
        !self.rejected && !self.remaining().is_zero()
    }

    fn from_session(session: &Session, jwt: String, deadline: Instant) -> Result<Self> {
        let account = &session.account;
        let profile = Profile {
            name: account["name"].as_str().unwrap_or_default().into(),
            qq: account["qq"].as_str().unwrap_or_default().into(),
            msid: account["msid"].as_str().filter(|value| !value.trim().is_empty()).map(str::to_owned),
            cloth: serde_json::from_value(account["cloth"].clone()).context("账号衣肤格式错误")?,
        };
        Ok(Self {
            profile,
            uuid: session.uuid()?,
            legacy_oid: session.uid()?.to_owned(),
            jwt,
            deadline,
            retry_at: Instant::now(),
            failures: 0,
            needs_password: false,
            rejected: false,
            store: None,
        })
    }
}

impl ServerApi {
    pub(crate) fn profile(&self) -> Profile {
        self.auth.token.read().unwrap().as_ref().map(|t| t.profile.clone()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_test_name(&self, name: &str) {
        if let Some(token) = self.auth.token.write().unwrap().as_mut() {
            token.profile.name = name.into();
        }
    }

    pub fn account_uuid(&self) -> Result<Uuid> {
        self.auth.token.read().unwrap().as_ref().map(|t| t.uuid).context("请先登录")
    }

    pub fn jwt(&self) -> Option<String> {
        self.auth.token.read().unwrap().as_ref().filter(|t| t.usable()).map(|t| t.jwt.clone())
    }

    pub fn reauth_required(&self) -> bool {
        self.auth.token.read().unwrap().as_ref().is_some_and(|t| t.needs_password || !t.usable())
    }

    pub fn logout(&self) {
        self.auth.token.write().unwrap().take();
    }

    #[cfg(test)]
    pub fn with_identity(self, legacy_oid: &str, uuid: Uuid) -> Self {
        {
            let mut slot = self.auth.token.write().unwrap();
            let token = slot.as_mut().expect("with_token required");
            token.uuid = uuid;
            token.legacy_oid = legacy_oid.into();
        }
        self
    }

    #[cfg(test)]
    pub(super) fn set_test_token(&mut self, jwt: &str) {
        let account = json!({
            "_id": "66a000000000000000000001",
            "uuid": "66a00000-0000-0000-0000-000100000000"
        });
        let deadline = Instant::now() + Duration::from_secs(3600);
        *self.auth.token.write().unwrap() = Some(Token::from_session(&Session { account }, jwt.into(), deadline).unwrap());
    }

    pub async fn login(&mut self, usr: &str, pwd: &str, spec: Option<Value>) -> Result<Session> {
        ensure!(!usr.trim().is_empty() && !pwd.trim().is_empty(), "未填写完整");
        self.login_with(json!({"usr":usr}), pwd, spec, None).await
    }

    pub async fn login_saved(&mut self, id: &str, info: &crate::credentials::LoginInfo, spec: Option<Value>) -> Result<Session> {
        ensure!(!info.needs_password, "请重新输入密码");
        let identity = if info.confirmed { json!({"uuid":info.uuid}) } else { json!({"usr":id}) };
        self.login_with(identity, &info.pwd, spec, Some((id, &info.uuid))).await
    }

    async fn login_with(&mut self, mut body: Value, pwd: &str, spec: Option<Value>, expected: Option<(&str, &str)>) -> Result<Session> {
        body["pwd"] = json!(pwd);
        body["loginId"] = json!(Uuid::now_v7());
        if let Some(spec) = spec {
            body["spec"] = json!(spec.to_string());
        }
        let (session, token, dm_list_enabled) = self.authenticate(&body).await?;
        if let Some((id, uuid)) = expected {
            ensure!(token.legacy_oid == id && token.uuid.to_string() == uuid, "登录的账号与本机记录不一致");
        }
        self.auth = Arc::new(Auth::default());
        *self.auth.token.write().unwrap() = Some(token);
        self.dm_list_enabled = dm_list_enabled;
        Ok(session)
    }

    async fn authenticate(&self, body: &Value) -> Result<(Session, Token, bool)> {
        let send = || self.clients.api().post(self.api_url("/player/login")).json(body).send();
        let mut started = Instant::now();
        let response = match send().await {
            Err(error) if error.is_connect() || error.is_timeout() => {
                started = Instant::now();
                send().await.map_err(connection_error)?
            }
            result => result.map_err(connection_error)?,
        };
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            anyhow::bail!(INVALID_PASSWORD);
        }
        let jwt = response.headers().get("jwt").and_then(|h| h.to_str().ok())
            .filter(|s| !s.trim().is_empty()).map(str::to_owned);
        let enabled = response.headers().get("X-RDI-DM-List-Enabled")
            .is_none_or(|value| !value.as_bytes().eq_ignore_ascii_case(b"false"));
        let envelope = decode(response).await?;
        let account = envelope.get("data").filter(|v| !v.is_null())
            .context(super::message(&envelope))?.clone();
        for key in ["_id", "qq", "name", "uuid"] {
            ensure!(account[key].is_string(), "服务器数据格式不兼容");
        }
        let session = Session { account };
        let id = session.uid()?;
        ensure!(id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && session.account.get("pwd").is_none(), "服务器数据格式不兼容");
        let jwt = jwt.context("登录凭据缺失")?;
        let deadline = login_deadline(&session, &jwt, started)?;
        let token = Token::from_session(&session, jwt, deadline)?;
        Ok((session, token, enabled))
    }

    pub fn save_login(&self, session: &Session, pwd: &str) -> Result<()> {
        self.save_to(self.store(), session, pwd)
    }

    fn save_to(&self, store: crate::credentials::Store, session: &Session, pwd: &str) -> Result<()> {
        let mut slot = self.auth.token.write().unwrap();
        let token = slot.as_mut().context("请先登录")?;
        ensure!(session.uuid()? == token.uuid && session.uid()? == token.legacy_oid, "账号不匹配");
        store.save_account(&session.account, pwd).context("登录成功，但本机密码未保存")?;
        token.store = Some(store);
        Ok(())
    }

    pub fn start_renewal(&self) {
        let weak = Arc::downgrade(&self.auth);
        let mut api = self.clone();
        api.auth = Arc::default();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let Some(auth) = weak.upgrade() else { break };
                let server = Self { auth, ..api.clone() };
                if server.account_uuid().is_err() { break; }
                if let Err(error) = server.current_jwt().await {
                    tracing::warn!(%error, "登录会话需要重新认证");
                }
            }
        });
    }

    pub(crate) fn renewal_backoff_active(&self) -> bool {
        self.auth.token.read().unwrap().as_ref().is_some_and(|token| {
            token.store.is_some() && !token.needs_password && Instant::now() < token.retry_at
        })
    }

    pub async fn current_jwt(&self) -> Result<String> {
        let needs_renewal = {
            let slot = self.auth.token.read().unwrap();
            let token = slot.as_ref().context("请先登录")?;
            token.store.is_some() && (!token.usable() || token.remaining() <= RENEW_BEFORE)
                && !token.needs_password && Instant::now() >= token.retry_at
        };
        if needs_renewal {
            self.renew(None, None).await?;
        }
        self.jwt().context("登录已过期，请重新登录")
    }

    pub async fn renew_after_401(&self, rejected: &str) -> Result<()> {
        self.renew(Some(rejected), None).await?;
        Ok(())
    }

    pub async fn refresh_profile(&self, password: Option<&str>) -> Result<Value> {
        self.renew(None, Some(password)).await?.context("账号资料刷新失败，请重新登录")
    }

    async fn renew(&self, rejected: Option<&str>, profile: Option<Option<&str>>) -> Result<Option<Value>> {
        let _guard = self.auth.renewal.lock().await;
        let (uuid, legacy_oid, store) = {
            let mut slot = self.auth.token.write().unwrap();
            let token = slot.as_mut().context("请先登录")?;
            if let Some(rejected) = rejected {
                if token.jwt != rejected {
                    return Ok(None);
                }
                token.rejected = true;
            }
            if profile.is_none() {
                if token.usable() && token.remaining() > RENEW_BEFORE {
                    return Ok(None);
                }
                ensure!(!token.needs_password, "密码已失效，请重新登录");
                ensure!(Instant::now() >= token.retry_at, "登录暂时无法恢复，请稍后重试");
            }
            let store = token.store.clone().context("登录已过期，请重新登录")?;
            if profile.flatten().is_some() {
                token.rejected = true;
                token.needs_password = true;
                store.needs_password(token.uuid).context("服务器已改密，请用新密码重新登录")?;
            }
            (token.uuid, token.legacy_oid.clone(), store)
        };
        let password = match profile.flatten() {
            Some(password) => password.to_owned(),
            None => store.saved(&legacy_oid)?.pwd,
        };
        let result = self.authenticate(&json!({"uuid": uuid, "pwd": password, "renew": true})).await;
        let mut slot = self.auth.token.write().unwrap();
        let token = slot.as_mut().context("会话已结束")?;
        match result {
            Ok((session, mut renewed, _)) => {
                if renewed.uuid != uuid || renewed.legacy_oid != legacy_oid {
                    token.rejected = true;
                    token.needs_password = true;
                    store.needs_password(uuid)?;
                    anyhow::bail!("重新认证返回了其他账号");
                }
                if profile.is_some() {
                    store.save_account(&session.account, &password).context("服务器已更新资料，本机保存失败，请重新登录")?;
                }
                renewed.store = Some(store);
                *token = renewed;
                Ok(Some(session.account))
            }
            Err(error) => {
                token.failures += 1;
                token.retry_at = Instant::now() + Duration::from_secs(5 << token.failures.min(5));
                if error.to_string() == INVALID_PASSWORD || profile.flatten().is_some() {
                    token.needs_password = true;
                    store.needs_password(uuid).context("保存密码失效状态失败")?;
                }
                if profile.is_none() && token.usable() {
                    return Ok(None);
                }
                Err(error)
            }
        }
    }

    pub async fn authorize(&self, request: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        let url = request.try_clone().context("请求不可重用")?.build()?.url().origin().ascii_serialization();
        ensure!(url == self.dm_origin || url == self.primary || url == super::direct_origin(&self.base())?, "认证地址不受信任");
        let jwt = self.current_jwt().await?;
        Ok(request.bearer_auth(jwt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{ISSUED, login_jwt};
    use crate::{credentials::Store, test_dir::TestDir};
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    const UUID: &str = "01a2ce8b-d541-7345-8abc-5f23ac19105f";
    const ID: &str = "6b36ec80c0804a2bd5000001";

    fn session() -> Session {
        Session { account: json!({"_id":ID, "uuid":UUID, "name":"New_1", "qq":"12345", "expiresAt":ISSUED+3600}) }
    }

    #[tokio::test]
    async fn login_uses_server_lifetime_even_with_eight_hours_of_clock_skew() -> Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        for issued in [now - 8 * 3600, now + 8 * 3600] {
            let mut account = session().account;
            account["expiresAt"] = json!(issued + 3600);
            let jwt = login_jwt(issued, issued + 3600);
            let (mut api, request) = super::super::tests::mock("200 OK", Some("application/json"),
                &json!({"code":0,"data":account}).to_string(), Some(&jwt)).await;
            let before = Instant::now();
            api.login("New_1", "testonly", None).await?;
            request.await?;
            let auth = api.auth.token.read().unwrap();
            let token = auth.as_ref().unwrap();
            assert!(token.deadline >= before + Duration::from_secs(3600));
            assert!(token.deadline <= Instant::now() + Duration::from_secs(3600));
            assert!(token.remaining() > RENEW_BEFORE);
        }
        Ok(())
    }

    #[test]
    fn login_counts_request_time_and_rejects_elapsed_or_invalid_lifetimes() -> Result<()> {
        let session = session();
        let exp = ISSUED + 3600;
        let started = Instant::now() - Duration::from_secs(5);
        let jwt = login_jwt(exp - 60, exp);
        assert_eq!(login_deadline(&session, &jwt, started)?, started + Duration::from_secs(60));
        for iat in [ISSUED - 1, exp - 5, exp, exp + 1] {
            assert!(login_deadline(&session, &login_jwt(iat, exp), started).is_err());
        }
        assert!(login_deadline(&session, &login_jwt(ISSUED, exp - 1), started).is_err());
        for malformed in ["a.!.b", "a.e30.b", "a.e30.b.c"] {
            assert!(login_deadline(&session, malformed, started).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn server_rejection_forces_renewal_even_if_local_deadline_has_not_passed() -> Result<()> {
        let next = login_jwt(ISSUED, ISSUED + 3600);
        let (mock, request) = super::super::tests::mock("200 OK", Some("application/json"),
            &json!({"code":0,"data":session().account}).to_string(), Some(&next)).await;
        let (_dir, api) = api(&mock.base())?;
        assert_eq!(api.current_jwt().await?, "first");
        api.renew_after_401("first").await?;
        assert_eq!(api.current_jwt().await?, next);
        request.await?;
        Ok(())
    }

    fn api(origin: &str) -> Result<(TestDir, ServerApi)> {
        let dir = TestDir::new("renew");
        let database = crate::data_db::path(&dir);
        crate::data_db::initialize(&database)?;
        let api = ServerApi::with_token("http://127.0.0.1:1", "first")
            .with_dm_origin(origin).with_identity(ID, UUID.parse()?);
        api.save_to(Store { database, environment: "test".into() }, &session(), "testonly")?;
        Ok((dir, api))
    }

    fn make_due(api: &ServerApi) {
        api.auth.token.write().unwrap().as_mut().unwrap().deadline = Instant::now()+RENEW_BEFORE;
    }

    #[tokio::test]
    #[ignore = "requires server/account-store/tests/rehearse.py"]
    async fn migrated_launcher_without_legacy_master() -> Result<()> {
        use crate::dm::{capabilities, identity::Identity, session::Session as Game};
        let port: std::num::NonZeroU16 = std::env::var("RDI_REHEARSAL_PORT")?.parse()?;
        let origin = format!("http://127.0.0.1:{port}");
        let mut server = ServerApi::with_token("http://127.0.0.1:1", "unused").with_dm_origin(&origin);
        let id = "66a000000000000000000001";
        let uuid: Uuid = "66a00000-0000-0000-0000-000100000000".parse()?;
        let dir = TestDir::new("migration-launcher");
        let database = crate::data_db::path(&dir);
        crate::data_db::initialize(&database)?;
        let store = Store { database, environment: origin.clone() };
        let path = dir.join("local_credentials.json");
        std::fs::write(&path, serde_json::to_vec(&json!({"loginInfos":{
            (id): {"qq":"12345", "name":"Old_1", "pwd":" testonly ", "lastLoggedTime":1}
        }}))?)?;
        store.import_legacy(&path)?;
        let account = store.saved(id)?;
        let session = server.login_saved(id, &account, None).await?;
        server.save_to(store.clone(), &session, &account.pwd)?;
        let client = crate::api::Client::connect(server.clone(), session).await?;
        assert!(store.saved(id)?.confirmed);
        assert_eq!(client.account_uuid()?, uuid);
        let dm = Game::new(Identity::new(&server)?, capabilities::for_game("1.21.1", "neoforge", true));
        make_due(&server);
        let (hosts, ids) = tokio::join!(client.dm_hosts(), client.player_ids([uuid, Uuid::now_v7()]));
        let hosts = hosts?;
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].creator_id, uuid);
        assert_eq!(ids?.get(&uuid).map(String::as_str), Some(id));
        assert!(server.auth.token.read().unwrap().as_ref().unwrap().remaining() > RENEW_BEFORE);
        for aud in ["api", "join", "tunnel"] {
            let req = json!({"aud":aud, "accountId":uuid, "origin":format!("{origin}/"),
                "hostId":(aud != "api").then_some(hosts[0].id)});
            let reply = dm.control("dm.ticket", &serde_json::to_vec(&req)?).await?;
            assert!(reply["ticket"].as_str().is_some_and(|s| s.split('.').count() == 2));
            assert!(reply.get("jwt").is_none());
        }
        server.logout();
        assert!(client.account_uuid().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn alternate_master_normalizes_the_default_https_port() -> Result<()> {
        let api = ServerApi::with_token(super::super::PRIMARY, "fixture");
        api.switch_base("https://bkrdi.calebxzhou.cn:443");
        let request = api.authorize(api.clients.api().get(api.api_url("/host/my"))).await?.build()?;
        assert!(request.headers().contains_key("Authorization"));
        assert!(api.authorize(api.clients.api().get("https://bkrdi.calebxzhou.cn:444/host/my")).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_renewals_share_a_single_request_and_ignore_stale_401() -> Result<()> {
        let next = login_jwt(ISSUED, ISSUED + 3600);
        let (mock, request) = super::super::tests::mock("200 OK", Some("application/json"),
            &json!({"code":0,"data":session().account}).to_string(), Some(&next)).await;
        let (_dir, api) = api(&mock.base())?;
        let clone = api.clone();
        make_due(&api);
        let (first, second) = tokio::join!(api.current_jwt(), clone.current_jwt());
        assert_eq!(first?, next);
        assert_eq!(second?, next);
        let raw = request.await?;
        let body: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1)?;
        assert_eq!(body, json!({"uuid":UUID,"pwd":"testonly","renew":true}));
        api.renew_after_401("first").await?;
        assert_eq!(clone.jwt().as_deref(), Some(next.as_str()));
        api.logout();
        assert!(clone.jwt().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn definitive_password_failure_stops_renewal_but_keeps_live_jwt() -> Result<()> {
        let (mock, request) = super::super::tests::mock("401 Unauthorized", None, "", None).await;
        let (_dir, api) = api(&mock.base())?;
        make_due(&api);
        assert_eq!(api.current_jwt().await?, "first");
        request.await?;
        let store = api.auth.token.read().unwrap().as_ref().unwrap().store.clone().unwrap();
        assert!(store.saved(ID)?.needs_password);
        api.auth.token.write().unwrap().as_mut().unwrap().deadline = Instant::now();
        assert!(api.current_jwt().await.is_err());
        assert!(api.jwt().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn login_follows_same_origin_redirect() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let initial = super::super::tests::read_request(&mut socket).await;
            socket.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /login\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
            let (mut socket, _) = listener.accept().await?;
            let redirected = super::super::tests::read_request(&mut socket).await;
            let body = json!({"code":0,"data":session().account}).to_string();
            let jwt = login_jwt(ISSUED, ISSUED + 3600);
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\njwt: {jwt}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            socket.write_all(response.as_bytes()).await?;
            Ok::<_, std::io::Error>((initial, redirected))
        });
        let (_dir, mut api) = api(&origin)?;
        assert_eq!(api.login("New_1", "testonly", None).await?.uid()?, ID);
        let (initial, redirected) = task.await??;
        assert!(redirected.starts_with("POST /login "));
        assert_eq!(initial.split_once("\r\n\r\n").unwrap().1, redirected.split_once("\r\n\r\n").unwrap().1);
        Ok(())
    }

    #[tokio::test]
    async fn login_and_authenticated_requests_reject_cross_origin_redirects() -> Result<()> {
        for status in [301,302,307,308] {
            for login in [true,false] {
                let target = TcpListener::bind("127.0.0.1:0").await?;
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let origin = format!("http://{}", listener.local_addr()?);
                let response = format!("HTTP/1.1 {status} Redirect\r\nLocation: http://{}/leak\r\nContent-Length: 0\r\n\r\n", target.local_addr()?);
                let task = tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let raw = super::super::tests::read_request(&mut socket).await;
                    socket.write_all(response.as_bytes()).await.unwrap();
                    raw
                });
                let (_dir, mut api) = api(&origin)?;
                if login {
                    assert!(api.login("New_1", "testonly", None).await.is_err());
                    assert!(task.await?.contains("testonly"));
                } else {
                    assert!(api.get::<Value>("/player/infos").await.is_err());
                    assert!(task.await?.to_lowercase().contains("authorization: bearer first"));
                }
                assert!(tokio::time::timeout(Duration::from_millis(20), target.accept()).await.is_err());
            }
        }
        Ok(())
    }
}
