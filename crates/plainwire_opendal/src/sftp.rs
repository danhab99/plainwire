//! SFTP places, through the system's `ssh` (see [`plainwire_sftp`]).
//!
//! `sftp://[user@]host[:port]/path` runs `ssh [-l user] [-p port] host -s
//! sftp`, so `~/.ssh/config`, the agent and keys work as for `ssh` itself.
//! One connection is kept and reused, and opened again if it drops.

use std::io;
use std::process::Command;
use std::sync::Mutex;

use opendal_core::raw::*;
use opendal_core::*;
use plainwire_sftp::{Sftp as Session, SshOptions};
use serde::{Deserialize, Serialize};

use crate::fs::{FsService, RemoteFs, Stat};

pub const SFTP_SCHEME: &str = "sftp";

/// Options for an SFTP place, under OpenDAL's names for its own SFTP
/// service where it has one.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SftpConfig {
    /// `sftp://host[:port]`, `ssh://host[:port]` or just `host`.
    pub endpoint: Option<String>,
    /// The directory on the server that holds the place.
    pub root: Option<String>,
    pub user: Option<String>,
    /// A private key file for ssh (`-i`).
    pub key: Option<String>,
    /// ssh's `StrictHostKeyChecking`: `yes`, `accept-new` or `no`.
    pub known_hosts_strategy: Option<String>,
    /// Run this command instead of ssh, split on whitespace (for testing
    /// against a local `sftp-server`).
    pub ssh_command: Option<String>,
}

impl Configurator for SftpConfig {
    type Builder = SftpBuilder;

    fn from_uri(uri: &OperatorUri) -> Result<Self> {
        let mut map = uri.options().clone();
        if let Some(authority) = uri.authority() {
            map.insert("endpoint".into(), format!("sftp://{authority}"));
        }
        if let Some(root) = uri.root() {
            map.insert("root".into(), root.to_string());
        }
        Self::from_iter(map)
    }

    fn into_builder(self) -> SftpBuilder {
        SftpBuilder { config: self }
    }
}

#[derive(Default, Debug)]
pub struct SftpBuilder {
    config: SftpConfig,
}

impl Builder for SftpBuilder {
    type Config = SftpConfig;

    fn build(self) -> Result<impl Service> {
        let c = self.config;
        let root = normalize_root(c.root.as_deref().unwrap_or("/"));
        let target = match &c.ssh_command {
            Some(cmd) => Target::Command(cmd.split_whitespace().map(String::from).collect()),
            None => {
                let endpoint = c.endpoint.clone().ok_or_else(|| {
                    Error::new(ErrorKind::ConfigInvalid, "an SFTP place needs an endpoint (sftp://host)")
                })?;
                let rest = endpoint
                    .strip_prefix("sftp://")
                    .or_else(|| endpoint.strip_prefix("ssh://"))
                    .unwrap_or(&endpoint)
                    .trim_end_matches('/');
                let (user_in_url, hostport) = match rest.rsplit_once('@') {
                    Some((u, h)) => (Some(u.to_string()), h),
                    None => (None, rest),
                };
                let (host, port) = match hostport.rsplit_once(':') {
                    Some((h, p)) => (h.to_string(), Some(p.parse::<u16>().map_err(|_| {
                        Error::new(ErrorKind::ConfigInvalid, "the SFTP port isn't a number").with_context("endpoint", &endpoint)
                    })?)),
                    None => (hostport.to_string(), None),
                };
                let mut options = Vec::new();
                if let Some(s) = &c.known_hosts_strategy {
                    options.push(format!("StrictHostKeyChecking={s}"));
                }
                Target::Ssh(SshOptions { host, port, user: c.user.clone().or(user_in_url), key: c.key.clone(), options })
            }
        };
        let name = match &target {
            Target::Ssh(o) => o.host.clone(),
            Target::Command(argv) => argv.first().cloned().unwrap_or_default(),
        };
        Ok(FsService::new(SFTP_SCHEME, &root, &name, Sftp { target, root: root.clone(), session: Mutex::new(None) }))
    }
}

#[derive(Debug, Clone)]
enum Target {
    Ssh(SshOptions),
    Command(Vec<String>),
}

/// A connection to an SFTP server.
#[derive(Debug)]
pub struct Sftp {
    target: Target,
    /// Absolute, with leading and trailing `/`.
    root: String,
    session: Mutex<Option<Session>>,
}

impl Sftp {
    fn abs(&self, path: &str) -> String {
        let p = format!("{}{}", self.root, path);
        if p.len() > 1 { p.trim_end_matches('/').to_string() } else { p }
    }

    fn connect(&self) -> io::Result<Session> {
        match &self.target {
            Target::Ssh(o) => Session::ssh(o),
            Target::Command(argv) => {
                let (prog, args) = argv
                    .split_first()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty ssh_command"))?;
                let mut c = Command::new(prog);
                c.args(args);
                Session::spawn(c)
            }
        }
    }

    /// Run `f` on the session, opening it if needed. A session that died is
    /// opened again and `f` tried once more.
    fn with<T>(&self, f: impl Fn(&mut Session) -> io::Result<T>) -> io::Result<T> {
        let mut guard = self.session.lock().unwrap_or_else(|p| p.into_inner());
        for attempt in 0..2 {
            if guard.as_mut().is_none_or(|s| !s.is_alive()) {
                *guard = Some(self.connect()?);
            }
            match f(guard.as_mut().unwrap()) {
                Ok(v) => return Ok(v),
                Err(e) if attempt == 0 && is_broken(&e) => *guard = None,
                Err(e) => return Err(e),
            }
        }
        unreachable!("the loop returns")
    }
}

fn is_broken(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionAborted
    )
}

impl RemoteFs for Sftp {
    fn stat(&self, path: &str) -> io::Result<Option<Stat>> {
        let abs = self.abs(path);
        self.with(|s| Ok(s.stat(&abs)?.map(|a| Stat { dir: a.is_dir(), size: a.size.unwrap_or(0) })))
    }

    fn read(&self, path: &str, offset: u64, len: Option<u64>) -> io::Result<Vec<u8>> {
        let abs = self.abs(path);
        self.with(|s| s.read(&abs, offset, len))
    }

    fn write(&self, path: &str, data: &[u8]) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| s.write(&abs, data))
    }

    fn remove(&self, path: &str) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| s.remove(&abs))
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| s.remove_dir(&abs))
    }

    fn list(&self, dir: &str) -> io::Result<Vec<(String, Stat)>> {
        let abs = self.abs(dir);
        self.with(|s| {
            Ok(s.read_dir(&abs)?
                .into_iter()
                .filter(|e| !e.name.contains(".plainwire-"))
                .map(|e| (e.name, Stat { dir: e.attrs.is_dir(), size: e.attrs.size.unwrap_or(0) }))
                .collect())
        })
    }

    fn create_dir(&self, path: &str) -> io::Result<()> {
        let abs = self.abs(path);
        self.with(|s| s.create_dir_all(&abs))
    }
}
