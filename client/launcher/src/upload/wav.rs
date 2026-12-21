//! Duration check for WAV files in the upload archive. Keep unreadable sounds intact.
const SILENCE: &[u8] = include_bytes!("../../assets/empty.wav");

pub(super) fn process(bytes: Vec<u8>) -> Vec<u8> {
    if longer_than_nine_seconds(&bytes) == Some(true) { SILENCE.to_vec() } else { bytes }
}

fn longer_than_nine_seconds(bytes: &[u8]) -> Option<bool> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut chunks = &bytes[12..];
    let mut format = None;
    let mut fact = None;
    loop {
        let (header, rest) = chunks.split_at_checked(8)?;
        let size = u32::from_le_bytes(header[4..].try_into().ok()?);
        // FFmpeg can leave both RIFF and data lengths unset when writing to a pipe.
        let len = if size == u32::MAX && &header[..4] == b"data" { rest.len() } else { size as usize };
        let payload = rest.get(..len)?;
        match &header[..4] {
            b"fmt " => format = Some(payload.get(..16)?),
            b"fact" => fact = Some(u32::from_le_bytes(payload.get(..4)?.try_into().ok()?)),
            b"data" => {
                let fmt = format?;
                let tag = u16::from_le_bytes(fmt[..2].try_into().ok()?);
                let rate = u32::from_le_bytes(fmt[4..8].try_into().ok()?);
                let align = u16::from_le_bytes(fmt[12..14].try_into().ok()?);
                if rate == 0 || align == 0 {
                    return None;
                }
                let frames = match tag {
                    1 | 3 | 0xfffe => len as u64 / u64::from(align),
                    _ => u64::from(fact.filter(|&n| n != u32::MAX)?),
                };
                return Some(frames > 9 * u64::from(rate));
            }
            _ => {}
        }
        chunks = rest.get(len + len % 2..)?;
    }
}
