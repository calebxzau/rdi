//! Shared by the offline account importer and dm-master.
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use sqlx::{PgConnection, PgPool};
use std::num::NonZeroU32;
use uuid::Uuid;

pub const SCHEMA_VERSION: i32 = 1;
const FORMAT: i32 = 1;
const ROUNDS: u32 = 600_000;
const CHECK: &[u8] = b"rdi-account-key-check";
const KDF: &str = "pbkdf2-sha256";

/// Verify effective grants, including inherited and PUBLIC privileges.
/// Use the connected role at startup, or the target login during migration.
pub async fn check_dm_permissions<'a>(
    executor: impl sqlx::PgExecutor<'a>,
    role: Option<&str>,
) -> Result<()> {
    let valid: bool = sqlx::query_scalar(include_str!("../check-dm-role.sql"))
        .bind(role)
        .fetch_one(executor)
        .await?;
    ensure!(valid, "invalid dm-master account privileges");
    Ok(())
}

/// Preserve the registration rule used by both the importer and account service.
pub fn name_units(name: &str) -> Option<usize> {
    let mut length = 0;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            length += 1;
        } else if matches!(c as u32, 0x4e00..=0x9fff | 0x3400..=0x4dbf | 0x20000..=0x2a6df |
            0x2a700..=0x2b73f | 0x2b740..=0x2b81f | 0x2b820..=0x2ceaf | 0xf900..=0xfaff | 0x2f800..=0x2fa1f)
        {
            length += 2;
        } else {
            return None;
        }
    }
    Some(length)
}

/// BSON's driver provides process randomness and a counter. Use this UUID's second
/// even when generation straddles the next second boundary.
pub fn new_ids() -> (Uuid, String) {
    let id = Uuid::now_v7();
    let seconds = id.get_timestamp().expect("v7 timestamp").to_unix().0;
    let mut oid = bson::oid::ObjectId::new().bytes();
    oid[..4].copy_from_slice(&(seconds as u32).to_be_bytes());
    (id, hex::encode(oid))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| anyhow::anyhow!("random source unavailable"))?;
    Ok(out)
}

pub struct PasswordCipher {
    key: aead::LessSafeKey,
    key_id: i32,
}
impl PasswordCipher {
    fn derive(secret: &str, salt: &[u8], rounds: u32, key_id: i32) -> Result<Self> {
        ensure!(
            !secret.is_empty() && salt.len() == 16 && key_id > 0,
            "invalid password key configuration"
        );
        ensure!(rounds == ROUNDS, "unsupported password key parameters");
        let mut key = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(rounds).unwrap(),
            salt,
            secret.as_bytes(),
            &mut key,
        );
        let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &key)
            .map_err(|_| anyhow::anyhow!("invalid AES key"))?;
        Ok(Self {
            key: aead::LessSafeKey::new(unbound),
            key_id,
        })
    }

    /// Requires a migration transaction. A second initialization is an error.
    pub async fn initialize(conn: &mut PgConnection, secret: &str) -> Result<Self> {
        let salt = random::<16>()?;
        let cipher = Self::derive(secret, &salt, ROUNDS, 1)?;
        let canary = cipher.seal(CHECK, CHECK)?;
        sqlx::query(
            "INSERT INTO public.account_crypto_meta
          (id,schema_version,format_version,key_id,kdf,kdf_params,salt,canary)
          VALUES(1,$1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(SCHEMA_VERSION)
        .bind(FORMAT)
        .bind(cipher.key_id)
        .bind(KDF)
        .bind(serde_json::json!({"rounds":ROUNDS}))
        .bind(&salt[..])
        .bind(canary)
        .execute(conn)
        .await?;
        Ok(cipher)
    }

    pub async fn load(pool: &PgPool, secret: &str) -> Result<Self> {
        Self::load_on(&mut *pool.acquire().await?, secret).await
    }

    pub async fn load_on(conn: &mut PgConnection, secret: &str) -> Result<Self> {
        let (version, format, key_id, kdf, rounds, salt, canary):
            (i32,i32,i32,String,i32,Vec<u8>,Vec<u8>) = sqlx::query_as(
            "SELECT schema_version,format_version,key_id,kdf,(kdf_params->>'rounds')::int,salt,canary
             FROM public.account_crypto_meta WHERE id=1")
            .fetch_one(conn).await.context("missing account crypto metadata")?;
        ensure!(
            version == SCHEMA_VERSION && format == FORMAT && kdf == KDF,
            "unsupported account schema or password format"
        );
        let cipher = Self::derive(secret, &salt, rounds as u32, key_id)?;
        ensure!(
            cipher
                .open(CHECK, &canary)
                .context("account password key check failed")?
                == CHECK,
            "account password key check failed"
        );
        Ok(cipher)
    }

    fn seal(&self, aad: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        let nonce = random::<12>()?;
        let mut result = nonce.to_vec();
        let mut body = data.to_vec();
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut body,
            )
            .map_err(|_| anyhow::anyhow!("account encryption failed"))?;
        result.extend_from_slice(&body);
        Ok(result)
    }

    fn open(&self, aad: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            bytes.len() >= 12 + aead::AES_256_GCM.tag_len(),
            "invalid account ciphertext"
        );
        let mut body = bytes[12..].to_vec();
        let nonce = aead::Nonce::assume_unique_for_key(bytes[..12].try_into().unwrap());
        self.key
            .open_in_place(nonce, aead::Aad::from(aad), &mut body)
            .map(|s| s.to_vec())
            .map_err(|_| anyhow::anyhow!("account authentication tag mismatch"))
    }

    pub fn encrypt(&self, id: Uuid, pwd: &str) -> Result<String> {
        let prefix = format!("v{FORMAT}:{}:", self.key_id);
        let bytes = self.seal(format!("{prefix}{id}").as_bytes(), pwd.as_bytes())?;
        Ok(prefix + &URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn decrypt(&self, id: Uuid, encoded: &str) -> Result<String> {
        let prefix = format!("v{FORMAT}:{}:", self.key_id);
        let encoded = encoded
            .strip_prefix(&prefix)
            .context("unknown password format or key")?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| anyhow::anyhow!("invalid account encoding"))?;
        String::from_utf8(self.open(format!("{prefix}{id}").as_bytes(), &bytes)?)
            .map_err(|_| anyhow::anyhow!("invalid account password text"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_identity_preserves_seconds_and_is_unique() {
        let mut used = std::collections::HashSet::new();
        for _ in 0..1024 {
            let (id, oid) = new_ids();
            assert_eq!(id.get_version_num(), 7);
            assert_eq!(
                bson::oid::ObjectId::parse_str(&oid)
                    .unwrap()
                    .timestamp()
                    .timestamp_millis()
                    / 1000,
                id.get_timestamp().unwrap().to_unix().0 as i64
            );
            assert!(used.insert(oid));
        }
    }
    #[test]
    fn only_the_original_row_and_key_can_read_a_password() -> Result<()> {
        let key = PasswordCipher::derive("test-key", &[3; 16], ROUNDS, 1)?;
        let other = PasswordCipher::derive("other-test-key", &[3; 16], ROUNDS, 1)?;
        let id = new_ids().0;
        let password = "  密码0123 ";
        let text = key.encrypt(id, password)?;
        assert_ne!(text, key.encrypt(id, password)?);
        assert_eq!(key.decrypt(id, &text)?, password);
        assert!(other.decrypt(id, &text).is_err());
        assert!(key.decrypt(new_ids().0, &text).is_err());
        assert!(key.decrypt(id, &text.replace("v1:1:", "v1:2:")).is_err());
        assert!(key.decrypt(id, &text[..text.len() - 3]).is_err());
        assert!(key.decrypt(id, password).is_err());
        Ok(())
    }
}
