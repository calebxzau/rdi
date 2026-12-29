pub mod dm;
pub(crate) mod dm_route;
pub mod model;
pub mod server;
pub mod sse;
use anyhow::{Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::Value;
use server::{ServerApi, Session};
#[allow(clippy::manual_is_multiple_of)]
pub(crate) mod java_discovery;

#[derive(Clone)]
pub struct Client {
    uid: String,
    dm_tickets: std::sync::Arc<dm::Tickets>,
    #[cfg(test)]
    pub(crate) test_dm_base: Option<String>,
    server: ServerApi,
}
impl Client {
    pub async fn connect(server: ServerApi, session: Session) -> Result<Self> {
        let uid = session.uid()?.to_owned();
        ensure!(session.uuid()? == server.account_uuid()?, "登录账号不一致");
        Ok(Self {
            #[cfg(test)]
            test_dm_base: None,
            server,
            uid,
            dm_tickets: Default::default(),
        })
    }

    /// A signed-in client for tests against a local server.
    #[cfg(test)]
    pub fn for_test(server: ServerApi, uid: &str, name: &str) -> Self {
        server.set_test_name(name);
        Self {
            test_dm_base: None,
            server,
            uid: uid.into(),
            dm_tickets: Default::default(),
        }
    }

    pub fn account_name(&self) -> String {
        self.server.profile().name
    }

    pub fn is_dav(&self) -> bool {
        self.account_name() == "davickk"
    }

    pub fn msid(&self) -> Option<String> {
        self.server.profile().msid
    }

    pub fn has_msid(&self) -> bool {
        self.msid().is_some()
    }

    /// Public downloads may redirect to a different CDN origin.
    pub fn public_http(&self) -> reqwest::Client {
        self.server.clients.public()
    }

    pub fn server(&self) -> &ServerApi {
        &self.server
    }
    pub fn account_uuid(&self) -> Result<uuid::Uuid> {
        self.server.account_uuid()
    }
    pub fn uid(&self) -> Result<String> {
        ensure!(!self.uid.is_empty(), "请先登录");
        Ok(self.uid.clone())
    }
    /// Resolve DM members and map template authors in batches. Missing rows stay unresolved.
    pub async fn player_ids(&self, uuids: impl IntoIterator<Item = uuid::Uuid>) -> Result<std::collections::HashMap<uuid::Uuid, String>> {
        let mut ids = std::collections::HashMap::new();
        let requested: Vec<_> = uuids.into_iter().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        for batch in requested.chunks(100) {
            let query = batch.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
            let players: Vec<crate::rooms::model::Friend> = self.get_query("/player/infos", &[("uuids", query)]).await?;
            for player in players {
                ensure!(batch.contains(&player.uuid) && player.id.len() == 24
                    && player.id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    && ids.insert(player.uuid, player.id).is_none(), "玩家资料映射错误");
            }
        }
        Ok(ids)
    }
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.server.get(path).await
    }
    pub async fn get_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        self.server.get_query(path, query).await
    }
    pub async fn post<T: DeserializeOwned + Default>(&self, path: &str, body: &Value) -> Result<T> {
        self.server.post(path, body).await
    }
}
