use super::valid_oid;
use crate::tickets::{TicketKeys, unix_seconds};
use anyhow::{Context, Result, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey, pkcs8::DecodePrivateKey};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

const LIFETIME: i64 = 3600;
const ISSUER: &str = "dm-master";
const AUDIENCE: [&str; 2] = ["dm-master", "server-master"];

pub(super) use dm_config::{JwtConfig, KeyConfig};

pub(super) struct Keys {
    jwt: SigningKey,
    kid: String,
    trusted: HashMap<String, VerifyingKey>,
    ticket: SigningKey,
    ticket_kid: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    alg: String,
    typ: String,
    kid: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    iss: String,
    aud: [String; 2],
    sub: String,
    uid: String,
    iat: i64,
    exp: i64,
}

fn raw_key(input: &str) -> Result<[u8; 32]> {
    STANDARD
        .decode(input.trim())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected a 32-byte Ed25519 key"))
}

fn valid_kid(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= 64
        && kid
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

impl Keys {
    pub(super) fn load(jwt: JwtConfig, ticket: KeyConfig, tickets: &TicketKeys) -> Result<Self> {
        ensure!(
            valid_kid(&ticket.kid) && valid_kid(&jwt.kid),
            "invalid signing key ID"
        );
        let bytes = STANDARD
            .decode(ticket.private_key.trim())
            .context("invalid ticket.private_key Base64")?;
        let ticket_key = if let Ok(seed) = <&[u8; 32]>::try_from(bytes.as_slice()) {
            SigningKey::from_bytes(seed)
        } else {
            // The Kotlin Master stored the original ticket signer as Base64 PKCS#8 DER.
            SigningKey::from_pkcs8_der(&bytes).map_err(|_| {
                anyhow::anyhow!(
                    "ticket.private_key must be a 32-byte seed or an Ed25519 PKCS#8 key"
                )
            })?
        };
        let jwt_key =
            SigningKey::from_bytes(&raw_key(&jwt.private_key).context("invalid jwt.private_key")?);
        ensure!(
            tickets.contains(&ticket_key.verifying_key()),
            "ticket signing key is absent from auth.ticket_public_keys"
        );
        let mut trusted = HashMap::new();
        for (kid, raw) in jwt.public_keys {
            ensure!(valid_kid(&kid), "invalid JWT key ID");
            let key = VerifyingKey::from_bytes(&raw_key(&raw)?)?;
            ensure!(
                !key.is_weak() && !tickets.contains(&key),
                "invalid or shared JWT verification key"
            );
            trusted.insert(kid, key);
        }
        let current = jwt_key.verifying_key();
        ensure!(
            !tickets.contains(&current),
            "JWT and ticket keys must be distinct"
        );
        ensure!(
            trusted
                .insert(jwt.kid.clone(), current)
                .is_none_or(|key| key == current),
            "JWT signing key does not match configured public key"
        );
        Ok(Self {
            jwt: jwt_key,
            kid: jwt.kid,
            trusted,
            ticket: ticket_key,
            ticket_kid: ticket.kid,
        })
    }

    pub(super) fn public_key_toml(&self) -> String {
        format!(
            "[jwt.publicKeys]\n\"{}\" = \"{}\"",
            self.kid,
            STANDARD.encode(self.jwt.verifying_key().as_bytes())
        )
    }

    pub(super) fn login(&self, id: Uuid, oid: &str, now: i64) -> (String, i64) {
        let header = Header {
            alg: "EdDSA".into(),
            typ: "JWT".into(),
            kid: self.kid.clone(),
        };
        let claims = Claims {
            iss: ISSUER.into(),
            aud: AUDIENCE.map(String::from),
            sub: id.to_string(),
            uid: oid.into(),
            iat: now,
            exp: now + LIFETIME,
        };
        let input = format!(
            "{}.{}",
            URL.encode(serde_json::to_vec(&header).unwrap()),
            URL.encode(serde_json::to_vec(&claims).unwrap())
        );
        (sign(&self.jwt, input), claims.exp)
    }

    pub(super) fn verify(&self, token: &str, now: i64) -> Option<(Uuid, String)> {
        if token.len() > 2048 {
            return None;
        }
        let (input, sig) = token.rsplit_once('.')?;
        let (header, payload) = input.split_once('.')?;
        let header: Header = serde_json::from_slice(&URL.decode(header).ok()?).ok()?;
        if header.alg != "EdDSA" || header.typ != "JWT" {
            return None;
        }
        let key = self.trusted.get(&header.kid)?;
        let signature = Signature::from_slice(&URL.decode(sig).ok()?).ok()?;
        key.verify_strict(input.as_bytes(), &signature).ok()?;
        let claims: Claims = serde_json::from_slice(&URL.decode(payload).ok()?).ok()?;
        let id = Uuid::parse_str(&claims.sub).ok()?;
        if claims.iss != ISSUER
            || claims.aud != AUDIENCE
            || id.is_nil()
            || id.to_string() != claims.sub
            || !valid_oid(&claims.uid)
            || claims.iat < 0
            || claims.iat > now
            || claims.exp <= now
            || claims.iat.checked_add(LIFETIME) != Some(claims.exp)
        {
            return None;
        }
        Some((id, claims.uid))
    }

    pub(super) fn ticket(
        &self,
        id: Uuid,
        name: &str,
        audience: &str,
        room: Option<Uuid>,
    ) -> Option<String> {
        let lifetime = match (audience, room) {
            ("api", None) => 1800,
            ("tunnel" | "join", Some(room)) if !room.is_nil() => 60,
            _ => return None,
        };
        let now = unix_seconds();
        let mut payload = serde_json::json!({
            "v": 1, "kid": self.ticket_kid, "aud": audience, "sub": id, "name": name,
            "jti": Uuid::now_v7(), "iat": now, "exp": now + lifetime,
        });
        if let Some(room) = room {
            payload["room"] = serde_json::json!(room);
        }
        Some(sign(&self.ticket, URL.encode(payload.to_string())))
    }
}

fn sign(key: &SigningKey, input: String) -> String {
    let signature = key.sign(input.as_bytes());
    format!("{input}.{}", URL.encode(signature.to_bytes()))
}
