use std::io;
use std::num::NonZeroU16;

use anyhow::{Result, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

use crate::wire::{Version, WriteWire};

use super::{Ready, TerminalFailure};

const PREFACE: &[u8; 4] = b"DMG2";
const ROLE_CONTROL: u8 = 1;
const ROLE_ATTACH: u8 = 2;
const ROLE_CONTROL_CLAIM: u8 = 3;
const MAX_TICKET_BYTES: usize = 2048;

const READY: u8 = 1;
const BUSY: u8 = 2;
const NO_PORT: u8 = 3;
const OPEN: u8 = 4;
const FAILED: u8 = 5;
const PING: u8 = 6;
const PONG: u8 = 7;
const HOST_NOT_FOUND: u8 = 8;
const MASTER_UNAVAILABLE: u8 = 9;
const CLAIM_REFUSED: u8 = 10;
const TICKET_REFUSED: u8 = 11;
const NOT_OWNER: u8 = 12;
const VERSION_OUTDATED: u8 = 13;

pub(super) enum RegistrationReply {
    Ready(Ready),
    Refused(TerminalFailure),
    MasterUnavailable,
    TicketRefused,
}

pub(super) enum ControlMessage {
    Open(u64),
    Ping,
}

pub(super) fn register_frame(
    host: Uuid,
    claim: Option<Uuid>,
    ticket: &str,
    base: &Version,
) -> Result<Vec<u8>> {
    ensure!(
        ticket.is_ascii() && (1..=MAX_TICKET_BYTES).contains(&ticket.len()),
        "invalid DM tunnel ticket"
    );
    let mut frame = Vec::with_capacity(80 + ticket.len());
    frame.extend_from_slice(PREFACE);
    frame.push(if claim.is_some() {
        ROLE_CONTROL_CLAIM
    } else {
        ROLE_CONTROL
    });
    frame.extend_from_slice(host.as_bytes());
    if let Some(claim) = claim {
        frame.extend_from_slice(claim.as_bytes());
    }
    frame.extend_from_slice(&(ticket.len() as u16).to_be_bytes());
    frame.extend_from_slice(ticket.as_bytes());
    frame.version(base, false)?;
    Ok(frame)
}

pub(super) async fn read_registration(
    stream: &mut (impl AsyncRead + Unpin),
    base: Version,
) -> io::Result<RegistrationReply> {
    let reply = match stream.read_u8().await? {
        READY => {
            let mut session = [0; 16];
            stream.read_exact(&mut session).await?;
            let game_port = NonZeroU16::new(stream.read_u16().await?)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zero DM game port"))?;
            RegistrationReply::Ready(Ready {
                session_id: Uuid::from_bytes(session),
                game_port,
                base,
            })
        }
        BUSY => RegistrationReply::Refused(TerminalFailure::Busy),
        NO_PORT => RegistrationReply::Refused(TerminalFailure::NoPort),
        HOST_NOT_FOUND => RegistrationReply::Refused(TerminalFailure::HostNotFound),
        MASTER_UNAVAILABLE => RegistrationReply::MasterUnavailable,
        CLAIM_REFUSED => RegistrationReply::Refused(TerminalFailure::ClaimRefused),
        TICKET_REFUSED => RegistrationReply::TicketRefused,
        NOT_OWNER => RegistrationReply::Refused(TerminalFailure::NotOwner),
        VERSION_OUTDATED => RegistrationReply::Refused(TerminalFailure::VersionOutdated),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown DM registration reply",
            ));
        }
    };
    Ok(reply)
}

pub(super) async fn read_control(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<ControlMessage> {
    match stream.read_u8().await? {
        OPEN => Ok(ControlMessage::Open(stream.read_u64().await?)),
        PING => Ok(ControlMessage::Ping),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown DM control message",
        )),
    }
}

pub(super) async fn write_attach(
    stream: &mut (impl AsyncWrite + Unpin),
    session: Uuid,
    connection: u64,
) -> io::Result<()> {
    let mut frame = [0; 29];
    frame[..4].copy_from_slice(PREFACE);
    frame[4] = ROLE_ATTACH;
    frame[5..21].copy_from_slice(session.as_bytes());
    frame[21..].copy_from_slice(&connection.to_be_bytes());
    write(stream, &frame).await
}

pub(super) async fn write_pong(stream: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
    write(stream, &[PONG]).await
}

pub(super) async fn write_failed(
    stream: &mut (impl AsyncWrite + Unpin),
    connection: u64,
) -> io::Result<()> {
    let mut frame = [0; 9];
    frame[0] = FAILED;
    frame[1..].copy_from_slice(&connection.to_be_bytes());
    write(stream, &frame).await
}

pub(super) async fn write(stream: &mut (impl AsyncWrite + Unpin), frame: &[u8]) -> io::Result<()> {
    stream.write_all(frame).await?;
    stream.flush().await
}
