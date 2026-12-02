//! plainwire's backends through a real OpenDAL `Operator`, driven by
//! `block_on` on the test's own thread.
//!
//! The network tests run against real servers: rclone serving S3 and FTP
//! (`PLAINWIRE_RCLONE`) and OpenSSH's sftp-server (`PLAINWIRE_SFTP_SERVER`).
//! The Nix check provides both; without them those tests are skipped.

use std::collections::BTreeMap;
use std::io;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use opendal_core::*;
use plainwire_opendal::block_on;
use plainwire_opendal::fs::{FsService, RemoteFs, Stat};

/// The calls duh makes, the same way on every backend.
fn exercise(op: &Operator) {
    block_on(async {
        op.write("config", b"x".to_vec()).await.unwrap();
        let big: Vec<u8> = (0..300_000u64).map(|i| (i * 7919 % 251) as u8).collect();
        op.write("objects/abc/def", big.clone()).await.unwrap();
        op.write("objects/abc/123", b"two".to_vec()).await.unwrap();
        op.write("config", b"y".to_vec()).await.unwrap();

        assert_eq!(op.read("objects/abc/def").await.unwrap().to_vec(), big);
        assert_eq!(op.read("config").await.unwrap().to_vec(), b"y");
        assert!(op.exists("config").await.unwrap());
        assert!(op.exists("objects/").await.unwrap());
        assert!(!op.exists("missing").await.unwrap());
        assert_eq!(op.read("missing").await.unwrap_err().kind(), ErrorKind::NotFound);

        let mut deep: Vec<String> = op
            .list_with("objects/")
            .recursive(true)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.metadata().is_file())
            .map(|e| e.path().to_string())
            .collect();
        deep.sort();
        assert_eq!(deep, ["objects/abc/123", "objects/abc/def"]);

        let mut top: Vec<String> = op
            .list("/")
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.path().trim_start_matches('/').to_string())
            .filter(|p| !p.is_empty())
            .collect();
        top.sort();
        assert_eq!(top, ["config", "objects/"]);

        op.delete("objects/abc/123").await.unwrap();
        op.delete("objects/abc/123").await.unwrap();
        assert!(!op.exists("objects/abc/123").await.unwrap());
    });
}

/// The names of this process's threads (Linux).
fn threads() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/proc/self/task")
        .unwrap()
        .map(|t| std::fs::read_to_string(t.unwrap().path().join("comm")).unwrap_or_default().trim().to_string())
        .collect();
    names.sort();
    names
}

/// A filesystem in memory: the smallest RemoteFs.
#[derive(Debug, Default)]
struct MemFs(Mutex<BTreeMap<String, Vec<u8>>>);

impl RemoteFs for MemFs {
    fn stat(&self, path: &str) -> io::Result<Option<Stat>> {
        let m = self.0.lock().unwrap();
        if let Some(v) = m.get(path) {
            return Ok(Some(Stat { dir: false, size: v.len() as u64 }));
        }
        let prefix = format!("{path}/");
        Ok(m.keys().any(|k| k.starts_with(&prefix)).then_some(Stat { dir: true, size: 0 }))
    }
    fn read(&self, path: &str, offset: u64, len: Option<u64>) -> io::Result<Vec<u8>> {
        let m = self.0.lock().unwrap();
        let v = m.get(path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let start = (offset as usize).min(v.len());
        let end = len.map_or(v.len(), |n| (start + n as usize).min(v.len()));
        Ok(v[start..end].to_vec())
    }
    fn write(&self, path: &str, data: &[u8]) -> io::Result<()> {
        self.0.lock().unwrap().insert(path.to_string(), data.to_vec());
        Ok(())
    }
    fn remove(&self, path: &str) -> io::Result<()> {
        self.0.lock().unwrap().remove(path);
        Ok(())
    }
    fn remove_dir(&self, _: &str) -> io::Result<()> {
        Ok(())
    }
    fn list(&self, dir: &str) -> io::Result<Vec<(String, Stat)>> {
        let m = self.0.lock().unwrap();
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let mut out: BTreeMap<String, Stat> = BTreeMap::new();
        for (k, v) in m.iter() {
            if let Some(rest) = k.strip_prefix(&prefix) {
                match rest.split_once('/') {
                    Some((d, _)) => out.insert(d.to_string(), Stat { dir: true, size: 0 }),
                    None => out.insert(rest.to_string(), Stat { dir: false, size: v.len() as u64 }),
                };
            }
        }
        if out.is_empty() && !dir.is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(out.into_iter().collect())
    }
    fn create_dir(&self, _: &str) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Default)]
struct MemBuilder;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct MemConfig {}

impl Configurator for MemConfig {
    type Builder = MemBuilder;
    fn into_builder(self) -> MemBuilder {
        MemBuilder
    }
}

impl Builder for MemBuilder {
    type Config = MemConfig;
    fn build(self) -> Result<impl raw::Service> {
        Ok(FsService::new("plainwire-mem", "/", "mem", MemFs::default()))
    }
}

#[test]
fn a_remote_fs_works_through_opendal_with_no_runtime() {
    let before = threads();
    let op = Operator::new(MemBuilder).unwrap();
    exercise(&op);
    assert_eq!(threads(), before, "using the backend created threads");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn tempdir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "plainwire-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An rclone server, stopped when dropped.
struct Rclone(Child);

impl Drop for Rclone {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn rclone(args: &[&str], port: u16, home: &std::path::Path) -> Option<Rclone> {
    let bin = std::env::var_os("PLAINWIRE_RCLONE")?;
    let child = Command::new(bin)
        .args(args)
        .env("HOME", home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(Rclone(child));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("rclone didn't start");
}

#[test]
fn s3_works_over_the_blocking_transport() {
    let dir = tempdir("s3");
    std::fs::create_dir_all(dir.join("bucket")).unwrap();
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let Some(_server) = rclone(
        &["serve", "s3", "--addr", &addr, "--auth-key", "key,secret", dir.to_str().unwrap()],
        port,
        &dir,
    ) else {
        eprintln!("skipped: set PLAINWIRE_RCLONE");
        return;
    };
    plainwire_opendal::install_defaults();
    let builder = opendal_service_s3::S3::default()
        .bucket("bucket")
        .root("/space")
        .endpoint(&format!("http://{addr}"))
        .region("us-east-1")
        .access_key_id("key")
        .secret_access_key("secret");
    let op = Operator::new(builder).unwrap();
    exercise(&op);
    assert_eq!(std::fs::read(dir.join("bucket/space/config")).unwrap(), b"y");
}

#[test]
fn ftp_works() {
    let dir = tempdir("ftp");
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let Some(_server) = rclone(
        &["serve", "ftp", "--addr", &addr, "--user", "duh", "--pass", "secret", dir.to_str().unwrap()],
        port,
        &dir,
    ) else {
        eprintln!("skipped: set PLAINWIRE_RCLONE");
        return;
    };
    plainwire_opendal::register_services(OperatorRegistry::get());
    let op = Operator::via_iter(
        plainwire_opendal::ftp::FTP_SCHEME,
        [
            ("endpoint".to_string(), format!("ftp://{addr}")),
            ("root".to_string(), "/space".to_string()),
            ("user".to_string(), "duh".to_string()),
            ("password".to_string(), "secret".to_string()),
        ],
    )
    .unwrap();
    exercise(&op);
    assert_eq!(std::fs::read(dir.join("space/config")).unwrap(), b"y");
}

#[test]
fn sftp_works() {
    let Some(server) = std::env::var_os("PLAINWIRE_SFTP_SERVER") else {
        eprintln!("skipped: set PLAINWIRE_SFTP_SERVER");
        return;
    };
    let dir = tempdir("sftp");
    plainwire_opendal::register_services(OperatorRegistry::get());
    let op = Operator::via_iter(
        plainwire_opendal::sftp::SFTP_SCHEME,
        [
            ("ssh_command".to_string(), server.to_string_lossy().to_string()),
            ("root".to_string(), dir.to_string_lossy().to_string()),
        ],
    )
    .unwrap();
    exercise(&op);
    assert_eq!(std::fs::read(dir.join("config")).unwrap(), b"y");
}
