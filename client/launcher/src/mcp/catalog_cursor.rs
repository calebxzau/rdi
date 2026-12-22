//! Public page positions. A checksum catches edits and use with different
//! filters. This does not grant access. Callers must still validate offsets.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

fn checksum(key: &impl Serialize, payload: &[u8]) -> [u8; 16] {
    let mut hash = Sha256::new();
    hash.update(b"rdi-catalog-page-v1");
    hash.update(serde_json::to_vec(key).expect("serializable catalog filters"));
    hash.update([0]);
    hash.update(payload);
    hash.finalize()[..16].try_into().unwrap()
}

pub(super) fn encode(key: &impl Serialize, state: &impl Serialize) -> String {
    let mut payload = serde_json::to_vec(state).expect("serializable catalog page position");
    payload.extend_from_slice(&checksum(key, &payload));
    URL_SAFE_NO_PAD.encode(payload)
}

pub(super) fn decode<T: DeserializeOwned>(key: &impl Serialize, token: &str) -> Option<T> {
    if token.len() > 1024 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
    let (payload, tag) = bytes.split_at(bytes.len().checked_sub(16)?);
    if checksum(key, payload) != tag {
        return None;
    }
    serde_json::from_slice(payload).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_is_bound_to_filters_and_position() {
        let key = ("get", "mr", "CaseSensitive");
        let token = encode(&key, &20);
        assert_eq!(decode::<usize>(&key, &token), Some(20));
        assert_eq!(decode::<usize>(&("get", "mr", "other"), &token), None);
        let mut bytes = URL_SAFE_NO_PAD.decode(&token).unwrap();
        bytes[0] = b'3';
        for bad in [
            URL_SAFE_NO_PAD.encode(bytes),
            "a".repeat(1025),
            "ab".into(),
            "###".into(),
        ] {
            assert_eq!(decode::<usize>(&key, &bad), None);
        }
    }
}
