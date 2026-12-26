//! MongoDB is never opened by the running account service.
use anyhow::{Context, Result, bail, ensure};
use bson::{Bson, Document, doc, oid::ObjectId, spec::BinarySubtype};
use futures_util::TryStreamExt;
use mongodb::Database;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

const SKIN: &str = "https://littleskin.cn/textures/526fe866ed25a7ee1cf894b81a2199aaa03f139803623a25a793f6ae57e22f02";

// Deliberately no Debug. Do not log account rows, Mongo errors or database constraint details.
#[derive(PartialEq)]
pub struct Account {
    pub id: Uuid,
    pub oid: String,
    pub name: String,
    pub pwd: String,
    pub qq: String,
    pub msid: Option<Uuid>,
    pub slim: bool,
    pub skin: String,
    pub cape: Option<String>,
}

fn historical_id(oid: ObjectId) -> Uuid {
    let mut bytes = [0; 16];
    bytes[..12].copy_from_slice(&oid.bytes());
    Uuid::from_bytes(bytes)
}

fn parse(doc: &Document) -> Result<Account> {
    let oid = doc.get_object_id("_id").context("_id")?;
    let id = historical_id(oid);
    let name = doc.get_str("name").context("name")?.to_owned();
    let qq = doc.get_str("qq").context("qq")?.to_owned();
    let pwd = doc.get_str("pwd").context("pwd")?.to_owned();
    ensure!(
        matches!(rdi_account_store::name_units(&name), Some(3..=24)),
        "name"
    );
    ensure!(
        (5..=10).contains(&qq.len()) && qq.bytes().all(|c| c.is_ascii_digit()),
        "qq"
    );
    ensure!((6..=16).contains(&pwd.encode_utf16().count()), "pwd");
    let msid = match doc.get("msid") {
        None | Some(Bson::Null) => None,
        Some(Bson::String(s)) => Some(Uuid::parse_str(s).context("msid")?),
        Some(Bson::Binary(b)) if b.subtype == BinarySubtype::Uuid => {
            Some(Uuid::from_slice(&b.bytes).context("msid")?)
        }
        _ => bail!("msid"),
    };
    let default = Document::new();
    let cloth = match doc.get("cloth") {
        None => &default,
        Some(Bson::Document(d)) => d,
        _ => bail!("cloth"),
    };
    let slim = match cloth.get("isSlim") {
        None => true,
        Some(Bson::Boolean(v)) => *v,
        _ => bail!("cloth.isSlim"),
    };
    let skin = match cloth.get("skin") {
        None => SKIN,
        Some(Bson::String(s)) if !s.trim().is_empty() => s,
        _ => bail!("cloth.skin"),
    }
    .to_owned();
    let cape = match cloth.get("cape") {
        None | Some(Bson::Null) => None,
        Some(Bson::String(s)) => (s != "null").then(|| s.clone()),
        _ => bail!("cloth.cape"),
    };
    Ok(Account {
        id,
        oid: oid.to_hex(),
        name,
        pwd,
        qq,
        msid,
        slim,
        skin,
        cape,
    })
}

#[derive(Default, PartialEq)]
pub struct Snapshot {
    pub accounts: BTreeMap<Uuid, Account>,
    pub receipts: BTreeMap<String, (&'static str, &'static str)>,
    pub conflicts: usize,
    pub pending: u64,
    pub orphans: usize,
}

impl Snapshot {
    pub async fn read(db: &Database) -> Result<Self> {
        let names = db.list_collection_names().await?;
        ensure!(
            names.iter().any(|n| n == "account"),
            "missing MongoDB account collection"
        );
        let mut accounts = BTreeMap::new();
        let mut names = HashSet::new();
        let mut qqs = HashSet::new();
        let mut bindings = HashSet::new();
        let mut conflicts = 0;
        let mut rows = db.collection::<Document>("account").find(doc! {}).await?;
        while let Some(row) = rows.try_next().await? {
            let item = match parse(&row) {
                Ok(item) => item,
                Err(error) => {
                    let id = row
                        .get_object_id("_id")
                        .map(|v| v.to_hex())
                        .unwrap_or_default();
                    eprintln!("invalid account id={id} field={error}");
                    conflicts += 1;
                    continue;
                }
            };
            for (field, ok) in [
                ("name", names.insert(item.name.clone())),
                ("qq", qqs.insert(item.qq.clone())),
                ("msid", item.msid.is_none_or(|v| bindings.insert(v))),
            ] {
                if !ok {
                    eprintln!("duplicate {field} id={}", item.oid);
                    conflicts += 1;
                }
            }
            accounts.insert(item.id, item);
        }
        let pending = db
            .collection::<Document>("account_mirror_pending")
            .count_documents(doc! {})
            .await?;
        let mut receipts = BTreeMap::new();
        let mut rows = db
            .collection::<Document>("receipt")
            .find(doc! {})
            .projection(doc! {"msg":1})
            .await?;
        while let Some(row) = rows.try_next().await? {
            let oid = row.get_object_id("_id").context("invalid receipt ID")?;
            // Never copy raw exception strings or sender details into a public response.
            let (state, msg) = match row.get_str("msg").unwrap_or("").trim() {
                "注册完成" => ("success", "注册完成"),
                "密码重置完成" => ("success", "密码重置完成"),
                "" | "处理中" => {
                    eprintln!("unresolved receipt id={oid}");
                    conflicts += 1;
                    continue;
                }
                _ => ("failed", "操作失败"),
            };
            receipts.insert(oid.to_hex(), (state, msg));
        }
        let mut orphans = 0;
        for (collection, owner, members) in [
            ("host", "ownerId", "members"),
            ("modpack", "authorId", "allowUploaderIds"),
        ] {
            let mut rows = db
                .collection::<Document>(collection)
                .find(doc! {})
                .projection(doc! {owner:1,members:1})
                .await?;
            while let Some(row) = rows.try_next().await? {
                let mut check = |oid: Option<ObjectId>| {
                    if !oid.is_some_and(|id| accounts.contains_key(&historical_id(id))) {
                        orphans += 1;
                        eprintln!(
                            "unresolved {collection} reference id={}",
                            row.get_object_id("_id")
                                .map(|v| v.to_hex())
                                .unwrap_or_default()
                        );
                    }
                };
                check(row.get_object_id(owner).ok());
                if let Some(list) = row.get(members).filter(|v| !matches!(v, Bson::Null)) {
                    for item in list.as_array().context("invalid member list")? {
                        check(
                            item.as_object_id()
                                .or_else(|| item.as_document()?.get_object_id("id").ok()),
                        );
                    }
                }
            }
        }
        Ok(Self {
            accounts,
            receipts,
            conflicts,
            pending,
            orphans,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_vector_and_defaults() -> Result<()> {
        let v: serde_json::Value = serde_json::from_str(include_str!(
            "../../../common/account-vectors/contract.json"
        ))?;
        let id = ObjectId::parse_str(v["identities"][0]["id"].as_str().unwrap())?;
        let mut d = doc! {"_id":id,"pwd":" 12345 ","name":"Old_1","qq":"12345","score":234,"allowUploadModpack":true,"cloth":{"cape":"null"}};
        let a = parse(&d)?;
        assert_eq!(a.id.to_string(), v["identities"][0]["uuid"]);
        assert!(a.cape.is_none() && a.slim && a.skin == SKIN && a.pwd == " 12345 ");
        d.insert("name", "a-1");
        assert!(parse(&d).is_err());
        d.insert("name", "汉1");
        let msid = Uuid::now_v7();
        d.insert(
            "msid",
            bson::Binary {
                subtype: BinarySubtype::Uuid,
                bytes: msid.as_bytes().to_vec(),
            },
        );
        assert_eq!(parse(&d)?.msid, Some(msid));
        d.insert("msid", "invalid");
        assert!(parse(&d).is_err());
        Ok(())
    }
}
