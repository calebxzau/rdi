use super::{Error, Result, Service};
use anyhow::ensure;
use rdi_account_store::new_ids;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub(super) const DEFAULT_SKIN: &str = "https://littleskin.cn/textures/526fe866ed25a7ee1cf894b81a2199aaa03f139803623a25a793f6ae57e22f02";

pub(super) async fn check_permissions(account: &PgPool, dm: &PgPool) -> anyhow::Result<()> {
    // Check effective privileges, including grants inherited from group roles or PUBLIC.
    let restricted = "
        NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = current_user AND (rolsuper OR rolcreaterole OR rolbypassrls))
        AND NOT EXISTS (
            SELECT 1 FROM pg_class WHERE oid IN (
                'public.account'::regclass, 'public.account_crypto_meta'::regclass,
                'public.auth_log'::regclass, 'public.receipt'::regclass
            ) AND pg_has_role(relowner, 'MEMBER')
        )";
    let query = format!(
        "SELECT {restricted}
        AND has_table_privilege('public.account','SELECT')
        AND has_table_privilege('public.account','INSERT')
        AND NOT has_table_privilege('public.account','DELETE,TRUNCATE,TRIGGER')
        AND NOT has_column_privilege('public.account','id','UPDATE')
        AND NOT has_column_privilege('public.account','legacy_oid','UPDATE')
        AND (SELECT bool_and(has_column_privilege('public.account', col, 'UPDATE'))
             FROM unnest(ARRAY['name','qq','pwd','msid','is_slim','skin','cape']) col)
        AND has_table_privilege('public.account_crypto_meta','SELECT')
        AND NOT has_any_column_privilege('public.account_crypto_meta','UPDATE,INSERT')
        AND NOT has_table_privilege('public.account_crypto_meta','DELETE,TRUNCATE,TRIGGER')
        AND has_table_privilege('public.auth_log','SELECT')
        AND has_table_privilege('public.auth_log','INSERT')
        AND has_table_privilege('public.auth_log','DELETE')
        AND NOT has_any_column_privilege('public.auth_log','UPDATE')
        AND NOT has_table_privilege('public.auth_log','TRUNCATE,TRIGGER')
        AND has_table_privilege('public.receipt','SELECT')
        AND has_table_privilege('public.receipt','INSERT')
        AND has_table_privilege('public.receipt','UPDATE')
        AND NOT has_table_privilege('public.receipt','DELETE,TRUNCATE,TRIGGER')"
    );
    let valid: bool = sqlx::query_scalar(&query).fetch_one(account).await?;
    ensure!(valid, "invalid account role privileges");
    let query = format!("SELECT {restricted}
        AND NOT has_column_privilege('public.account','pwd','SELECT')
        AND NOT has_any_column_privilege('public.account','INSERT,UPDATE')
        AND NOT has_table_privilege('public.account','DELETE,TRUNCATE,TRIGGER')
        AND NOT EXISTS (
            SELECT 1 FROM unnest(ARRAY['public.auth_log','public.receipt','public.account_crypto_meta']) t
            WHERE has_any_column_privilege(t,'SELECT,INSERT,UPDATE')
               OR has_table_privilege(t,'DELETE,TRUNCATE,TRIGGER')
        )");
    let valid: bool = sqlx::query_scalar(&query).fetch_one(dm).await?;
    ensure!(valid, "invalid DM role privileges");
    Ok(())
}

#[derive(Clone, Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Cloth {
    #[serde(default)]
    pub is_slim: bool,
    pub skin: String,
    pub cape: Option<String>,
}

impl Default for Cloth {
    fn default() -> Self {
        Self {
            is_slim: true,
            skin: DEFAULT_SKIN.into(),
            cape: None,
        }
    }
}

impl Cloth {
    pub fn validate(&self) -> Result<()> {
        let valid = |url: &str| {
            (url.starts_with("https://") || url.starts_with("http://"))
                && !url.chars().any(|c| c.is_control() || c.is_whitespace())
                && reqwest::Url::parse(url).is_ok_and(|url| {
                    url.has_host() && url.username().is_empty() && url.password().is_none()
                })
        };
        if !valid(&self.skin) {
            return Err(Error::Invalid("皮肤链接格式错误"));
        }
        if self.cape.as_deref().is_some_and(|cape| !valid(cape)) {
            return Err(Error::Invalid("披风链接格式错误"));
        }
        Ok(())
    }
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    let mut length = 0;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            length += 1;
        } else if matches!(c as u32, 0x4e00..=0x9fff | 0x3400..=0x4dbf | 0x20000..=0x2a6df |
            0x2a700..=0x2b73f | 0x2b740..=0x2b81f | 0x2b820..=0x2ceaf | 0xf900..=0xfaff | 0x2f800..=0x2fa1f)
        {
            length += 2;
        } else {
            return Err(Error::Invalid("昵称只能包含字母数字汉字_"));
        }
    }
    if !(3..=24).contains(&length) {
        return Err(Error::Invalid("昵称长度应在3~24（一个汉字算两个）"));
    }
    Ok(())
}

pub(super) fn validate_qq(qq: &str) -> Result<()> {
    if !(5..=10).contains(&qq.len()) || !qq.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Invalid("QQ号格式不正确"));
    }
    Ok(())
}

pub(super) fn validate_pwd(pwd: &str) -> Result<()> {
    // Kotlin String.length counts UTF-16 code units.
    if !(6..=16).contains(&pwd.encode_utf16().count()) {
        return Err(Error::Invalid("密码长度须在6~16个字符"));
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct Registration {
    pub name: String,
    pub qq: String,
    pub pwd: String,
}

impl Registration {
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        validate_qq(&self.qq)?;
        validate_pwd(&self.pwd)
    }
}

impl Service {
    pub(super) async fn cleanup(&self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM public.auth_log WHERE logged_at <= now() - interval '90 days'")
            .execute(&self.pool)
            .await?;
        sqlx::query("UPDATE public.receipt SET msg = NULL, operation = NULL
            WHERE status IN ('success','failed') AND expires_at <= now() AND (msg IS NOT NULL OR operation IS NOT NULL)")
            .execute(&self.pool).await?;
        Ok(())
    }

    pub(super) fn encrypt(&self, id: Uuid, pwd: &str) -> Result<String> {
        self.cipher.encrypt(id, pwd).map_err(|_| {
            tracing::error!("account password encryption failed");
            Error::Unavailable
        })
    }

    pub(super) fn matches_password(&self, id: Uuid, encoded: &str, pwd: &str) -> Result<bool> {
        use subtle::ConstantTimeEq;
        let plain = self.cipher.decrypt(id, encoded).map_err(|_| {
            tracing::error!("account password authentication failed");
            Error::Unavailable
        })?;
        Ok(bool::from(plain.as_bytes().ct_eq(pwd.as_bytes())))
    }

    pub(super) async fn register(
        &self,
        conn: &mut PgConnection,
        req: &Registration,
        msid: Option<Uuid>,
        cloth: &Cloth,
    ) -> Result<()> {
        req.validate()?;
        for _ in 0..3 {
            let (id, oid) = new_ids();
            let pwd = self.encrypt(id, &req.pwd)?;
            let inserted = sqlx::query(
                "INSERT INTO public.account(id,legacy_oid,name,qq,pwd,msid,is_slim,skin,cape)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(oid)
            .bind(&req.name)
            .bind(&req.qq)
            .bind(pwd)
            .bind(msid)
            .bind(cloth.is_slim)
            .bind(&cloth.skin)
            .bind(&cloth.cape)
            .execute(&mut *conn)
            .await?;
            if inserted.rows_affected() == 1 {
                return Ok(());
            }
            // A retry of a successful Microsoft registration returns the original result.
            // QQ retries are deduplicated by the receipt, even if the player changes details later.
            let rows: Vec<(Uuid, String, String, Option<Uuid>, String)> = sqlx::query_as(
                "SELECT id,name,qq,msid,pwd FROM public.account WHERE name=$1 OR qq=$2 OR msid=$3",
            )
            .bind(&req.name)
            .bind(&req.qq)
            .bind(msid)
            .fetch_all(&mut *conn)
            .await?;
            for (id, name, qq, bound, pwd) in rows {
                if msid.is_some()
                    && bound == msid
                    && qq == req.qq
                    && name == req.name
                    && self.matches_password(id, &pwd, &req.pwd)?
                {
                    return Ok(());
                }
                if qq == req.qq {
                    return Err(Error::Invalid("QQ被占用"));
                }
                if name == req.name {
                    return Err(Error::Invalid("昵称被占用"));
                }
                if bound == msid {
                    return Err(Error::Invalid("此微软账号已被使用"));
                }
            }
        }
        Err(Error::Unavailable)
    }

    pub(super) async fn reset(
        &self,
        conn: &mut PgConnection,
        qq: Option<&str>,
        msid: Option<Uuid>,
        pwd: &str,
    ) -> Result<()> {
        validate_pwd(pwd)?;
        let id: Uuid =
            sqlx::query_scalar("SELECT id FROM public.account WHERE qq=$1 OR msid=$2 FOR UPDATE")
                .bind(qq)
                .bind(msid)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or(Error::Missing("无此账号"))?;
        sqlx::query("UPDATE public.account SET pwd=$1 WHERE id=$2")
            .bind(self.encrypt(id, pwd)?)
            .bind(id)
            .execute(conn)
            .await?;
        Ok(())
    }
}
