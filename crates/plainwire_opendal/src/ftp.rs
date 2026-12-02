//! FTP and FTPS places, through suppaftp's blocking client.
//!
//! `ftp://host[:port]` is plain FTP; `ftps://host[:port]` upgrades the
//! control and data connections to TLS (explicit FTPS, `AUTH TLS`). One
//! connection is kept and reused, and opened again if it drops.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opendal_core::raw::*;
use opendal_core::*;
use serde::{Deserialize, Serialize};
use suppaftp::list::{File, ListParser};
use suppaftp::types::{FileType, Response};
use suppaftp::{FtpError, RustlsConnector, RustlsFtpStream, Status};

use crate::fs::{FsService, RemoteFs, Stat};

pub const FTP_SCHEME: &str = "ftp";
pub const FTPS_SCHEME: &str = "ftps";

/// Options for an FTP place, under OpenDAL's names for its own FTP service.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct FtpConfig {
    /// `ftp://host[:port]` or `ftps://host[:port]`.
    pub endpoint: Option<String>,
    /// The directory on the server that holds the place.
    pub root: Option<String>,
    pub user: Option<String>,
    pub password: Option<String>,
}

impl Configurator for FtpConfig {
    type Builder = FtpBuilder;

    fn from_uri(uri: &OperatorUri) -> Result<Self> {
        let mut map = uri.options().clone();
        if let Some(authority) = uri.authority() {
            map.insert("endpoint".into(), format!("{}://{}", uri.scheme(), authority));
        }
        if let Some(root) = uri.root() {
            map.insert("root".into(), root.to_string());
        }
        Self::from_iter(map)
    }

    fn into_builder(self) -> FtpBuilder {
        FtpBuilder { config: self }
    }
}

#[derive(Default, Debug)]
pub struct FtpBuilder {
    config: FtpConfig,
}

impl Builder for FtpBuilder {
    type Config = FtpConfig;

    fn build(self) -> Result<impl Service> {
        let endpoint = self.config.endpoint.clone().ok_or_else(|| {
            Error::new(ErrorKind::ConfigInvalid, "an FTP place needs an endpoint (ftp://host)")
        })?;
        let (tls, rest) = if let Some(rest) = endpoint.strip_prefix("ftps://") {
            (true, rest)
        } else if let Some(rest) = endpoint.strip_prefix("ftp://") {
            (false, rest)
        } else {
            (false, endpoint.as_str())
        };
        let hostport = rest.trim_end_matches('/');
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => {
                let port = p.parse::<u16>().map_err(|_| {
                    Error::new(ErrorKind::ConfigInvalid, "the FTP port isn't a number").with_context("endpoint", &endpoint)
                })?;
                (h.trim_matches(|c| c == '[' || c == ']').to_string(), port)
            }
            _ => (hostport.to_string(), 21),
        };
        let root = normalize_root(self.config.root.as_deref().unwrap_or("/"));
        let ftp = Ftp {
            host: host.clone(),
            port,
            tls,
            user: self.config.user.clone().unwrap_or_else(|| "anonymous".into()),
            password: self.config.password.clone().unwrap_or_default(),
            root: root.clone(),
            conn: Mutex::new(None),
        };
        let scheme = if tls { FTPS_SCHEME } else { FTP_SCHEME };
        Ok(FsService::new(scheme, &root, &host, ftp))
    }
}

/// A connection to an FTP server.
pub struct Ftp {
    host: String,
    port: u16,
    tls: bool,
    user: String,
    password: String,
    /// Absolute, with leading and trailing `/`.
    root: String,
    conn: Mutex<Option<RustlsFtpStream>>,
}

impl std::fmt::Debug for Ftp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ftp").field("host", &self.host).field("port", &self.port).field("tls", &self.tls).finish()
    }
}

impl Ftp {
    fn abs(&self, path: &str) -> String {
        format!("{}{}", self.root, path)
    }

    fn connect(&self) -> io::Result<RustlsFtpStream> {
        let mut s = RustlsFtpStream::connect((self.host.as_str(), self.port)).map_err(to_io)?;
        if self.tls {
            let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(io::Error::other)?
                .with_root_certificates(roots)
                .with_no_client_auth();
            s = s.into_secure(RustlsConnector::from(Arc::new(config)), &self.host).map_err(to_io)?;
        }
        s.login(self.user.as_str(), self.password.as_str()).map_err(to_io)?;
        s.transfer_type(FileType::Binary).map_err(to_io)?;
        Ok(s)
    }

    /// Run `f` on the connection, opening it if needed. A connection that
    /// broke is opened again and `f` tried once more.
    fn with<T>(&self, f: impl Fn(&mut RustlsFtpStream) -> Result<T, FtpError>) -> io::Result<T> {
        let mut guard = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(self.connect()?);
            }
            match f(guard.as_mut().unwrap()) {
                Ok(v) => return Ok(v),
                Err(FtpError::ConnectionError(_)) if attempt == 0 => *guard = None,
                Err(e) => return Err(to_io(e)),
            }
        }
        unreachable!("the loop returns")
    }

    fn mkdirs(s: &mut RustlsFtpStream, abs_dir: &str) -> Result<(), FtpError> {
        let mut at = String::new();
        for part in abs_dir.split('/').filter(|p| !p.is_empty()) {
            at.push('/');
            at.push_str(part);
            if s.cwd(&at).is_err() {
                if let Err(e) = s.mkdir(&at) {
                    // Made by someone else in the meantime is fine.
                    if s.cwd(&at).is_err() {
                        return Err(e);
                    }
                }
            }
        }
        s.cwd("/")
    }
}

impl RemoteFs for Ftp {
    fn stat(&self, path: &str) -> io::Result<Option<Stat>> {
        let abs = self.abs(path);
        self.with(|s| stat_on(s, &abs))
    }

    fn read(&self, path: &str, offset: u64, len: Option<u64>) -> io::Result<Vec<u8>> {
        let abs = self.abs(path);
        self.with(|s| {
            if offset > 0 {
                s.resume_transfer(offset as usize)?;
            }
            let mut data = match s.retr_as_buffer(&abs) {
                Ok(c) => c.into_inner(),
                // Servers word "no such file" differently; ask directly.
                Err(FtpError::UnexpectedResponse(r)) => {
                    return Err(match stat_on(s, &abs)? {
                        None => missing(),
                        Some(_) => FtpError::UnexpectedResponse(r),
                    })
                }
                Err(e) => return Err(e),
            };
            if let Some(n) = len {
                data.truncate(n as usize);
            }
            Ok(data)
        })
    }

    fn write(&self, path: &str, data: &[u8]) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let abs = self.abs(path);
        let tmp = format!("{abs}.plainwire-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        self.with(|s| {
            if let Some((parent, _)) = abs.rsplit_once('/') {
                Ftp::mkdirs(s, parent)?;
            }
            // Upload under a temporary name, then rename into place, so
            // readers never see half a file.
            s.put_file(&tmp, &mut io::Cursor::new(data))?;
            if s.rename(&tmp, &abs).is_err() {
                // Some servers won't rename over an existing file.
                let _ = s.rm(&abs);
                if let Err(e) = s.rename(&tmp, &abs) {
                    let _ = s.rm(&tmp);
                    return Err(e);
                }
            }
            Ok(())
        })
    }

    fn remove(&self, path: &str) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| match s.rm(&abs) {
            Err(FtpError::UnexpectedResponse(r)) if r.status == Status::FileUnavailable => Ok(()),
            other => other,
        })
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| s.rmdir(&abs))
    }

    fn list(&self, dir: &str) -> io::Result<Vec<(String, Stat)>> {
        let abs = self.abs(dir);
        let abs = abs.trim_end_matches('/');
        let at = if abs.is_empty() { "/" } else { abs };
        self.with(|s| {
            if s.cwd(at).is_err() {
                s.cwd("/")?;
                return Err(missing());
            }
            s.cwd("/")?;
            let files: Vec<File> = match s.mlsd(Some(at)) {
                Ok(lines) => lines.iter().filter_map(|l| ListParser::parse_mlsd(l).ok()).collect(),
                // Servers without MLSD: parse `ls -l` style lines.
                Err(FtpError::UnexpectedResponse(_)) => {
                    s.list(Some(at))?.iter().filter_map(|l| ListParser::parse_posix(l).or_else(|_| ListParser::parse_dos(l)).ok()).collect()
                }
                Err(e) => return Err(e),
            };
            Ok(files
                .into_iter()
                .filter(|f| f.name() != "." && f.name() != "..")
                .filter(|f| !f.name().contains(".plainwire-"))
                .map(|f| (f.name().to_string(), Stat { dir: f.is_directory(), size: f.size() as u64 }))
                .collect())
        })
    }

    fn create_dir(&self, path: &str) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| Ftp::mkdirs(s, &abs))
    }
}

/// What is at `abs`: one MLST where the server has it, else CWD and SIZE.
fn stat_on(s: &mut RustlsFtpStream, abs: &str) -> Result<Option<Stat>, FtpError> {
    match s.mlst(Some(abs)) {
        Ok(line) => {
            if let Ok(f) = ListParser::parse_mlst(&line) {
                return Ok(Some(Stat { dir: f.is_directory(), size: f.size() as u64 }));
            }
        }
        Err(FtpError::UnexpectedResponse(r)) if r.status == Status::FileUnavailable => return Ok(None),
        Err(FtpError::UnexpectedResponse(_)) => {}
        Err(e) => return Err(e),
    }
    // Servers without MLST: a directory is something we can enter; some
    // servers answer SIZE for directories too, so ask that first.
    if s.cwd(abs).is_ok() {
        s.cwd("/")?;
        return Ok(Some(Stat { dir: true, size: 0 }));
    }
    match s.size(abs) {
        Ok(n) => Ok(Some(Stat { dir: false, size: n as u64 })),
        Err(FtpError::UnexpectedResponse(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The reply that means "nothing there" (550), which [`to_io`] turns into
/// `NotFound`.
fn missing() -> FtpError {
    FtpError::UnexpectedResponse(Response { status: Status::FileUnavailable, body: b"no such file or directory".to_vec() })
}

fn to_io(e: FtpError) -> io::Error {
    match e {
        FtpError::ConnectionError(e) => e,
        FtpError::UnexpectedResponse(r) if r.status == Status::FileUnavailable => io::Error::new(
            io::ErrorKind::NotFound,
            format!("FTP: {}", String::from_utf8_lossy(&r.body).trim()),
        ),
        other => io::Error::other(format!("FTP: {other}")),
    }
}
