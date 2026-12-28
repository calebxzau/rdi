//! Private Temurin distribution for each shipped launcher platform.
//! Refresh filenames, sizes and SHA-256 together from Adoptium's release metadata.
use super::{Jdk, exe, test_candidate};
use crate::{
    digests::{self, Algorithm},
    download::{Downloader, Source},
    tasks::{Cancellation, Context as Task},
};
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::Path};

struct Distribution {
    path: &'static str,
    size: u64,
    sha256: &'static str,
    home: &'static str,
}

fn distribution(os: &str, arch: &str) -> Result<Distribution> {
    Ok(match (os, arch) {
        ("windows", "x86_64") => Distribution {
            path: "x64/windows/OpenJDK25U-jdk_x64_windows_hotspot_25.0.5.1_2.zip",
            size: 141_295_462,
            sha256: "849d380ab0a64d9098e7d3a2de28beb73841c3b255c8284f019ccd8748c5eb5b",
            home: "jdk-25.0.5.1+2",
        },
        ("linux", "x86_64") => Distribution {
            path: "x64/linux/OpenJDK25U-jdk_x64_linux_hotspot_25.0.5.1_2.tar.gz",
            size: 141_362_230,
            sha256: "760f91b22c3efc9bd1b64ff950598231be82928cc807e30691a0e7a2995a62c0",
            home: "jdk-25.0.5.1+2",
        },
        ("macos", "aarch64") => Distribution {
            path: "aarch64/mac/OpenJDK25U-jdk_aarch64_mac_hotspot_25.0.5.1_2.tar.gz",
            size: 136_452_381,
            sha256: "248353ea41be39d5d2c1c67c7ce0ae4d1668966aacd0c5308464bc1be42f677b",
            home: "jdk-25.0.5.1+2/Contents/Home",
        },
        _ => bail!("请安装支持分代Shenandoah的64位JDK25，当前平台暂无自动下载包"),
    })
}

fn huawei_distribution(os: &str, arch: &str) -> Result<Distribution> {
    Ok(match (os, arch) {
        ("windows", "x86_64") => Distribution {
            path: "OpenJDK25U-jdk_x64_windows_hotspot_25.0.4.1_1.zip",
            size: 141_167_264,
            sha256: "00c847d804f4a78e9f04f2683faf14fed898535b177b7fc704486cb0284e9283",
            home: "jdk-25.0.4.1+1",
        },
        ("linux", "x86_64") => Distribution {
            path: "OpenJDK25U-jdk_x64_linux_hotspot_25.0.4.1_1.tar.gz",
            size: 141_329_719,
            sha256: "dbb698396d478e7fa2b1e50f4103324b2a99b90569ee27c33f2261f9215cf41e",
            home: "jdk-25.0.4.1+1",
        },
        ("macos", "aarch64") => Distribution {
            path: "OpenJDK25U-jdk_aarch64_mac_hotspot_25.0.4.1_1.tar.gz",
            size: 136_355_078,
            sha256: "61979887f7506a24a57439ff99adb8b3a7fc89977d9cfe3b8984f58a981b7b9d",
            home: "jdk-25.0.4.1+1/Contents/Home",
        },
        _ => bail!("请安装支持分代Shenandoah的64位JDK25，当前平台暂无自动下载包"),
    })
}

impl Distribution {
    fn verify(&self, path: &Path, cancel: &Cancellation) -> Result<()> {
        ensure!(fs::metadata(path)?.len() == self.size, "Java25压缩包大小不符");
        ensure!(digests::hash(path, Algorithm::Sha256, cancel)? == self.sha256, "Java25压缩包SHA256校验失败");
        Ok(())
    }

    /// The archive has already been checked against the pinned Adoptium digest.
    fn extract(&self, archive: &Path, dir: &Path) -> Result<()> {
        let input = fs::File::open(archive)?;
        if self.path.ends_with(".zip") {
            zip::ZipArchive::new(input)?.extract(dir)?;
        } else {
            tar::Archive::new(flate2::read::GzDecoder::new(input)).unpack(dir)?;
        }
        Ok(())
    }
}

const TUNA: &str = "https://mirrors.tuna.tsinghua.edu.cn/Adoptium/25/jdk/";
const HUAWEI: &str = "https://mirrors.huaweicloud.com/eclipse/temurin-compliance/temurin/25/jdk-25.0.4.1%2B1/";

async fn download_archive(
    downloader: &Downloader,
    archive: &Path,
    task: &Task,
    mirrors: [(&str, &str, Distribution); 2],
) -> Result<Distribution> {
    // Different releases must never share ranges, partial files or checksums.
    let mut failures = Vec::new();
    for (name, base, package) in mirrors {
        task.cancel.check()?;
        task.progress(format!("正在从{name}下载Java25"), Some(0.0));
        let source = Source {
            url: format!("{base}{}", package.path),
            ..Default::default()
        };
        let result = downloader.stream_once(&source, package.size, archive, &task.cancel, &|p| {
            task.progress(format!("{name}下载Java25 {}", crate::packs::human_file_size(p.bytes)),
                Some(p.bytes as f32 / package.size as f32));
        }).await.and_then(|()| package.verify(archive, &task.cancel));
        match result {
            Ok(()) => return Ok(package),
            Err(error) => {
                task.cancel.check()?;
                tracing::warn!(url = %source.url, %error, "Java25单连接下载失败");
                failures.push(format!("{name}：{error:#}"));
            }
        }
    }
    bail!("Java25下载失败：{}", failures.join("；"))
}

pub(super) async fn install(runtime: &Path, task: &Task) -> Result<Jdk> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let mirrors = [
        ("清华镜像", TUNA, distribution(os, arch)?),
        ("华为云", HUAWEI, huawei_distribution(os, arch)?),
    ];
    install_from(runtime, task, mirrors).await
}

async fn install_from(runtime: &Path, task: &Task, mirrors: [(&str, &str, Distribution); 2]) -> Result<Jdk> {
    let http = crate::api::server::http_client(&crate::paths::data_dir())?;
    fs::create_dir_all(runtime)?;
    let stage = tempfile::Builder::new().prefix(".jdk25-").tempdir_in(runtime)?;
    let archive = stage.path().join("download");
    let package = download_archive(&Downloader { http }, &archive, task, mirrors).await?;
    task.progress("正在解压并检查Java25", None);
    let cancel = task.cancel.clone();
    let target = runtime.join("jdk25");
    tokio::task::spawn_blocking(move || {
        cancel.check()?;
        package.extract(&archive, stage.path()).context("解压Java25失败")?;
        activate(&stage.path().join(package.home), &target, &cancel)
    })
    .await?
}

fn activate(home: &Path, target: &Path, cancel: &Cancellation) -> Result<Jdk> {
    cancel.check()?;
    let java = |dir: &Path| dir.join("bin").join(exe("java"));
    let mut jdk = test_candidate(&java(home)).context("新下载的Java25未通过分代Shenandoah检查")?;
    cancel.begin_commit()?;
    // A previous incomplete installation must never hide a working new one.
    // Preserve unrecognized contents outside the staging folder.
    let mut backup = None;
    if target.try_exists()? {
        if let Some(existing) = test_candidate(&java(target)) {
            return Ok(existing);
        }
        let old = target.with_file_name(format!("jdk25-old-{}", uuid::Uuid::now_v7()));
        fs::rename(target, &old).context("无法移出旧Java25，请关闭游戏后重试")?;
        tracing::warn!(path = %old.display(), "已保留不可用的Java25目录");
        backup = Some(old);
    }
    if let Err(error) = fs::rename(home, target) {
        if let Some(old) = backup {
            fs::rename(&old, target).with_context(|| format!("切换Java25失败({error})，旧目录保留在{}", old.display()))?;
        }
        return Err(error).context("切换Java25目录失败");
    }
    jdk.java_home = target.to_owned();
    Ok(jdk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tasks::Manager, test_dir::TestDir};

    #[tokio::test]
    async fn forbidden_or_corrupt_primary_switches_to_a_fresh_get() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = TestDir::new("jdk-fallback");
        let archive = dir.join("download");
        let task = Manager::default().begin("JDK".into(), "jdk".into()).unwrap();
        let downloader = Downloader { http: reqwest::Client::builder().no_proxy().build()? };
        for status in ["403 Forbidden", "200 OK"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let base = format!("http://{}/", listener.local_addr()?);
            let server = tokio::spawn(async move {
                for (path, code, body) in [("primary", status, "bad!"), ("backup", "200 OK", "abc")] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(socket.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8(request).unwrap();
                    assert!(request.starts_with(&format!("GET /{path} ")));
                    assert!(!request.to_ascii_lowercase().contains("range:"));
                    let response = format!("HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    socket.write_all(response.as_bytes()).await.unwrap();
                }
            });
            let mut primary = distribution("windows", "x86_64")?;
            primary.path = "primary";
            primary.size = 4;
            let mut backup = huawei_distribution("windows", "x86_64")?;
            backup.path = "backup";
            backup.size = 3;
            backup.sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
            let package = download_archive(&downloader, &archive, &task, [
                ("清华镜像", &base, primary), ("华为云", &base, backup),
            ]).await?;
            server.await?;
            assert_eq!(package.home, "jdk-25.0.4.1+1");
            assert_eq!(fs::read(&archive)?, b"abc");
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "downloads the Huawei Cloud fallback into a temporary directory"]
    async fn download_huawei_fallback() -> Result<()> {
        let dir = TestDir::new("jdk-huawei-live");
        let task = Manager::default().begin("JDK".into(), "jdk".into()).unwrap();
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let jdk = install_from(&dir, &task, [
            ("清华镜像", "http://127.0.0.1:0/", distribution(os, arch)?),
            ("华为云", HUAWEI, huawei_distribution(os, arch)?),
        ]).await?;
        assert!(jdk.version_text.contains("25.0.4.1"));
        Ok(())
    }

    #[test]
    fn refuses_wrong_size_and_wrong_hash() -> Result<()> {
        let dir = TestDir::new("jdk-integrity");
        let archive = dir.join("download");
        let mut package = distribution("windows", "x86_64")?;
        fs::write(&archive, b"abc")?;
        let cancel = Cancellation::default();
        assert!(package.verify(&archive, &cancel).is_err());
        package.size = 3;
        assert!(package.verify(&archive, &cancel).is_err());
        package.sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        package.verify(&archive, &cancel)
    }

    #[test]
    fn invalid_or_cancelled_install_leaves_previous_files_intact() -> Result<()> {
        let dir = TestDir::new("jdk-staging");
        let target = dir.join("jdk25");
        fs::create_dir(&target)?;
        fs::write(target.join("release"), "old")?;
        let cancel = Cancellation::default();
        let broken = dir.join("incomplete");
        assert!(activate(&broken, &target, &cancel).is_err());
        cancel.cancel();
        assert!(activate(&broken, &target, &cancel).is_err());
        assert_eq!(fs::read_to_string(target.join("release"))?, "old");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "downloads the pinned Temurin archive into a temporary directory"]
    async fn download_and_reuse_private_jdk() -> Result<()> {
        let dir = TestDir::new("rdi-jdk-live");
        let runtime = dir.join("runtime");
        let task = Manager::default().begin("JDK".into(), "jdk".into()).unwrap();
        let jdk = install(&runtime, &task).await?;
        assert_eq!(jdk.java_home, runtime.join("jdk25"));
        assert_eq!(fs::read_dir(&runtime)?.count(), 1);
        assert!(jdk.java().is_file());
        let next = super::super::find_best(&dir, &jdk.java_home).context("未复用免安装版")?;
        assert_eq!(next.java_home, jdk.java_home);
        println!("{} {}", next.java().display(), next.version_text);
        #[cfg(windows)]
        {
            let extracted = dir.join("jdk-25.0.5.1+2");
            fs::rename(&jdk.java_home, &extracted)?;
            let found = super::super::find_best(&dir, &jdk.java_home).context("未识别启动器旁的JDK")?;
            assert_eq!(found.java_home, extracted);
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a verified Windows ZIP and a non-Shenandoah JDK 25"]
    #[cfg(windows)]
    async fn mixed_jdk_candidates() -> Result<()> {
        let root = TestDir::new("jdk-mixed");
        let archive = std::path::PathBuf::from(std::env::var("RDI_TEST_JDK_ZIP")?);
        let bad = std::path::PathBuf::from(std::env::var("RDI_TEST_JDK_INCOMPATIBLE")?);
        let package = distribution("windows", "x86_64")?;
        let cancel = Cancellation::default();
        package.verify(&archive, &cancel)?;
        package.extract(&archive, &root)?;
        let home = root.join(package.home);
        let java = bad.join("bin/java.exe");
        let properties = super::super::run_probe(&java, &["-XshowSettings:properties", "-version"])?;
        super::super::validate_probe(&properties, &super::super::run_probe(&bad.join("bin/javac.exe"), &["-version"])?)?;
        assert!(super::super::probe_shenandoah(&java).is_err());
        assert!(!super::super::usable_override(java.to_str().unwrap(), &[]).await?);
        assert!(super::super::usable_override(java.to_str().unwrap(), &["-XX:+UseG1GC".into()]).await?);
        let good = home.join("bin/java.exe");
        let valid = super::super::validate_all(&[java, good.clone()]);
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].java(), good);
        fs::write(root.join("available_jdks.txt"), bad.to_string_lossy().as_bytes())?;
        let target = root.join("jdk25");
        fs::create_dir(&target)?;
        fs::write(target.join("release"), "incomplete")?;
        let jdk = activate(&home, &target, &cancel)?;
        let best = super::super::find_best(&root, &target).context("未找到兼容JDK")?;
        assert_eq!(best.java(), jdk.java());
        println!("rejected {} and selected {}", bad.display(), best.version_text);
        Ok(())
    }
}
