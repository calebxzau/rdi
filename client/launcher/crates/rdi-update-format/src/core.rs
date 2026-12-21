//! Wire format shared by the Core publisher and launcher.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::io::{BufRead, Read, Write};

pub const FILE: &str = "rdi-core.jar";
pub const SLUGS: [&str; 4] = [
    "1.7.10-forge",
    "1.20.1-forge",
    "1.20.1-fabric",
    "1.21.1-neoforge",
];
pub const MAX_COMPRESSED: u64 = 64 << 20;
pub const MAX_RAW: u64 = 128 << 20;

pub fn managed_path(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(dir, name)| dir.eq_ignore_ascii_case("mods") && managed(name))
}

pub fn managed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == FILE
        || lower
            .strip_prefix("rdi-5-mc-client-")
            .and_then(|v| v.strip_suffix(".jar"))
            .is_some_and(|s| {
                SLUGS.contains(&s)
                    || matches!(
                        s,
                        "1.19.2-forge" | "1.18.2-forge" | "1.16.5-forge" | "1.12.2-cleanroom"
                    )
            })
}

pub fn valid_hash(hash: &str) -> bool {
    hash.len() == 40
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema: u32,
    pub slug: String,
    pub file: String,
    pub encoding: String,
    pub size: u64,
    pub sha1: String,
    pub compressed_size: u64,
    pub compressed_sha1: String,
}

impl Manifest {
    pub fn validate(&self, slug: &str) -> Result<()> {
        ensure!(
            SLUGS.contains(&slug)
                && self.slug == slug
                && self.schema == 1
                && self.file == FILE
                && self.encoding == "zstd",
            "RDI核心清单版本不匹配"
        );
        ensure!(
            valid_hash(&self.sha1) && valid_hash(&self.compressed_sha1),
            "RDI核心摘要无效"
        );
        ensure!(
            (1..=MAX_RAW).contains(&self.size)
                && (1..=MAX_COMPRESSED).contains(&self.compressed_size),
            "RDI核心文件大小无效"
        );
        Ok(())
    }

    /// The caller checks the compressed digest before opening the stream.
    pub fn decode(
        &self,
        input: impl BufRead,
        mut out: impl Write,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        self.validate(&self.slug)?;
        let mut reader = zstd::Decoder::with_buffer(input)?.single_frame();
        reader.window_log_max(27)?;
        let mut hash = Sha1::new();
        let mut size = 0;
        let mut buf = vec![0; 65536];
        loop {
            check()?;
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            ensure!(size <= self.size, "RDI核心解压超限");
            hash.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        ensure!(
            reader.finish().fill_buf()?.is_empty(),
            "RDI核心压缩包有多余数据"
        );
        ensure!(
            size == self.size && format!("{:x}", hash.finalize()) == self.sha1,
            "RDI核心校验失败"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha1_hex;

    #[test]
    fn exact_names_only() {
        for slug in SLUGS {
            assert!(managed_path(&format!("mods/rdi-5-mc-client-{slug}.jar")));
        }
        assert!(managed_path("MODS/RDI-CORE.JAR"));
        assert!(managed_path("mods/rdi-5-mc-client-1.12.2-cleanroom.jar"));
        assert!(!managed_path("mods/rdi-5-mc-client-custom.jar"));
        assert!(!managed_path("other/rdi-core.jar"));
    }

    #[test]
    fn one_bounded_frame() -> Result<()> {
        let frame = zstd::encode_all(&b"test"[..], 1)?;
        let mut m = Manifest {
            schema: 1,
            slug: SLUGS[0].into(),
            file: FILE.into(),
            encoding: "zstd".into(),
            size: 4,
            sha1: sha1_hex(b"test"),
            compressed_size: frame.len() as u64,
            compressed_sha1: sha1_hex(&frame),
        };
        let decode = |m: &Manifest, bytes: &[u8]| m.decode(bytes, std::io::sink(), || Ok(()));
        decode(&m, &frame)?;
        assert!(m.validate(SLUGS[1]).is_err());
        assert!(decode(&m, &frame.repeat(2)).is_err());
        assert!(decode(&m, &[&frame[..], b"x"].concat()).is_err());
        assert!(decode(&m, &frame[..frame.len() - 1]).is_err());
        assert!(
            m.decode(frame.as_slice(), std::io::sink(), || anyhow::bail!(
                "cancelled"
            ))
            .is_err()
        );
        m.size = 3;
        assert!(decode(&m, &frame).unwrap_err().to_string().contains("超限"));
        m.size = 4;
        m.sha1 = "f".repeat(40);
        assert!(decode(&m, &frame).is_err());
        Ok(())
    }
}
