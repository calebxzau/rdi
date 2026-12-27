//! Compiled only inside live.py's private loopback build.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;
use rdi_account_store::PasswordCipher;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};
use uuid::Uuid;

#[derive(Deserialize)]
struct Fixture {
    port: u16,
    password: String,
    players: Vec<(Uuid, String, String, String)>,
    signer: String,
}

fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("random source unavailable"))?;
    Ok(bytes)
}

#[tokio::main]
async fn main() -> Result<()> {
    let input: Fixture = serde_json::from_reader(std::io::stdin())?;
    ensure!(input.port != 5432 && STANDARD.decode(&input.signer)?.len() == 32);
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(input.port)
        .username("postgres")
        .password(&input.password)
        .database("rdi");
    let mut conn = PgConnection::connect_with(&options).await?;
    let mut tx = conn.begin().await?;
    sqlx::raw_sql(include_str!("account.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../../../account-store/upgrade.sql"))
        .execute(&mut *tx)
        .await?;
    let secret = hex::encode(random()?);
    let cipher = PasswordCipher::initialize(&mut tx, &secret).await?;
    for (id, oid, player, qq) in input.players {
        sqlx::query("INSERT INTO account(id,legacy_oid,name,pwd,qq,skin) VALUES ($1,$2,$3,$4,$5,'http://127.0.0.1:1/skin')")
            .bind(id).bind(oid).bind(player).bind(cipher.encrypt(id, "isolated")?).bind(qq)
            .execute(&mut *tx).await?;
    }
    sqlx::raw_sql(include_str!("../../../account-store/finalize.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let ticket = SigningKey::from_bytes(&random()?);
    println!(
        r#"[auth]
gateway_token='{}'
ticket_public_keys=['{}','{}']
password_key='{}'
[jwt]
kid='live-jwt'
private_key='{}'
[ticket]
kid='live-ticket'
private_key='{}'"#,
        hex::encode(random()?),
        input.signer,
        STANDARD.encode(ticket.verifying_key().as_bytes()),
        secret,
        STANDARD.encode(random()?),
        STANDARD.encode(ticket.to_bytes())
    );
    Ok(())
}
