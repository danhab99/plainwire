//! Blocking SFTP over your system's `ssh`, with no async runtime.
//!
//! [`Sftp::ssh`] runs `ssh <host> -s sftp`, so your `~/.ssh/config`, agent
//! and keys work as they do for `ssh` itself, and talks the SFTP protocol
//! ([`plainwire_sftp_proto`]) over its standard input and output. Every call
//! blocks until the server answers.

use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use plainwire_sftp_proto::{self as proto, open, status, Attrs, Decoder, Reply, Request};

pub use plainwire_sftp_proto::Attrs as FileAttrs;

/// How much to ask for in one read. OpenSSH answers up to 255 KiB; servers
/// may answer less, and the client asks again.
const READ_CHUNK: u32 = 255 * 1024;
/// How much to send in one write.
const WRITE_CHUNK: usize = 255 * 1024;

/// What to run to reach the server.
#[derive(Debug, Clone, Default)]
pub struct SshOptions {
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// A private key file (`ssh -i`).
    pub key: Option<String>,
    /// Extra `-o` options for ssh, such as `StrictHostKeyChecking=accept-new`.
    pub options: Vec<String>,
}

impl SshOptions {
    /// `ssh [-p port] [-l user] [-i key] [-o …] host -s sftp`.
    pub fn command(&self) -> Command {
        let mut c = Command::new("ssh");
        if let Some(port) = self.port {
            c.arg("-p").arg(port.to_string());
        }
        if let Some(user) = &self.user {
            c.arg("-l").arg(user);
        }
        if let Some(key) = &self.key {
            c.arg("-i").arg(key);
        }
        for o in &self.options {
            c.arg("-o").arg(o);
        }
        c.arg(&self.host).arg("-s").arg("sftp");
        c
    }
}

/// One entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub attrs: Attrs,
}

/// A connection to an SFTP server.
pub struct Sftp {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    decoder: Decoder,
    next_id: u32,
    /// The server can rename over an existing file
    /// (`posix-rename@openssh.com`).
    posix_rename: bool,
}

impl std::fmt::Debug for Sftp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sftp").field("pid", &self.child.id()).finish()
    }
}

impl Drop for Sftp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sftp {
    /// Connect through `ssh` (see [`SshOptions::command`]).
    pub fn ssh(options: &SshOptions) -> io::Result<Sftp> {
        Sftp::spawn(options.command())
    }

    /// Run `command` and speak SFTP over its standard input and output. The
    /// command's standard error is passed through, so ssh can ask for a
    /// password or report a problem.
    pub fn spawn(mut command: Command) -> io::Result<Sftp> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut s = Sftp { child, stdin, stdout, decoder: Decoder::new(), next_id: 0, posix_rename: false };
        s.stdin.write_all(&proto::init())?;
        s.stdin.flush()?;
        match s.recv()? {
            Reply::Version { version, extensions } => {
                if version < proto::VERSION {
                    return Err(other(format!("the server speaks SFTP version {version}, not 3")));
                }
                s.posix_rename = extensions.iter().any(|(n, _)| n == b"posix-rename@openssh.com");
            }
            r => return Err(other(format!("expected the server's version, got {r:?}"))),
        }
        Ok(s)
    }

    /// Whether the connection still works (the process hasn't exited).
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Attributes of `path`, following symlinks; `None` if it doesn't exist.
    pub fn stat(&mut self, path: &str) -> io::Result<Option<Attrs>> {
        match self.call(Request::Stat { path: path.into() })? {
            Reply::Attrs { attrs, .. } => Ok(Some(attrs)),
            Reply::Status { code: status::NO_SUCH_FILE, .. } => Ok(None),
            r => Err(unexpected(r)),
        }
    }

    /// The canonical absolute form of `path`.
    pub fn realpath(&mut self, path: &str) -> io::Result<String> {
        match self.call(Request::RealPath { path: path.into() })? {
            Reply::Name { mut names, .. } if !names.is_empty() => {
                Ok(String::from_utf8_lossy(&names.remove(0).filename).into_owned())
            }
            r => Err(unexpected(r)),
        }
    }

    /// Read `len` bytes of `path` from `offset` (to the end with `None`).
    pub fn read(&mut self, path: &str, offset: u64, len: Option<u64>) -> io::Result<Vec<u8>> {
        let handle = self.open_handle(path, open::READ)?;
        let result = (|| {
            let mut out = Vec::new();
            let mut at = offset;
            loop {
                let want = match len {
                    Some(n) if out.len() as u64 >= n => break,
                    Some(n) => (n - out.len() as u64).min(READ_CHUNK as u64) as u32,
                    None => READ_CHUNK,
                };
                match self.call(Request::Read { handle: handle.clone(), offset: at, len: want })? {
                    Reply::Data { data, .. } => {
                        at += data.len() as u64;
                        out.extend_from_slice(&data);
                    }
                    Reply::Status { code: status::EOF, .. } => break,
                    r => return Err(unexpected(r)),
                }
            }
            Ok(out)
        })();
        self.close_handle(handle)?;
        result
    }

    /// Write `data` to `path`, replacing it, and create missing parent
    /// directories. Where the server can rename over a file, the data goes
    /// to a temporary name first, so readers never see half of it.
    pub fn write(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        if let Some((parent, _)) = path.rsplit_once('/') {
            if !parent.is_empty() {
                self.create_dir_all(parent)?;
            }
        }
        if !self.posix_rename {
            return self.write_in_place(path, data);
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tmp = format!("{path}.plainwire-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        self.write_in_place(&tmp, data)?;
        match self.call(proto::posix_rename(tmp.as_bytes(), path.as_bytes()))? {
            Reply::Status { code: status::OK, .. } => Ok(()),
            r => {
                let _ = self.remove(&tmp);
                Err(unexpected(r))
            }
        }
    }

    fn write_in_place(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        let handle = self.open_handle(path, open::WRITE | open::CREATE | open::TRUNCATE)?;
        let result = (|| {
            let mut at = 0u64;
            for chunk in data.chunks(WRITE_CHUNK) {
                let req = Request::Write { handle: handle.clone(), offset: at, data: chunk.to_vec() };
                self.expect_ok(req)?;
                at += chunk.len() as u64;
            }
            Ok(())
        })();
        self.close_handle(handle)?;
        result
    }

    /// The entries of directory `path`, without `.` and `..`.
    pub fn read_dir(&mut self, path: &str) -> io::Result<Vec<DirEntry>> {
        let handle = match self.call(Request::OpenDir { path: path.into() })? {
            Reply::Handle { handle, .. } => handle,
            r => return Err(unexpected(r)),
        };
        let result = (|| {
            let mut out = Vec::new();
            loop {
                match self.call(Request::ReadDir { handle: handle.clone() })? {
                    Reply::Name { names, .. } => {
                        for n in names {
                            let name = String::from_utf8_lossy(&n.filename).into_owned();
                            if name != "." && name != ".." {
                                out.push(DirEntry { name, attrs: n.attrs });
                            }
                        }
                    }
                    Reply::Status { code: status::EOF, .. } => break,
                    r => return Err(unexpected(r)),
                }
            }
            Ok(out)
        })();
        self.close_handle(handle)?;
        result
    }

    /// Remove the file `path`. Removing a file that isn't there is not an
    /// error.
    pub fn remove(&mut self, path: &str) -> io::Result<()> {
        match self.call(Request::Remove { path: path.into() })? {
            Reply::Status { code: status::OK | status::NO_SUCH_FILE, .. } => Ok(()),
            r => Err(unexpected(r)),
        }
    }

    /// Remove the empty directory `path`.
    pub fn remove_dir(&mut self, path: &str) -> io::Result<()> {
        match self.call(Request::Rmdir { path: path.into() })? {
            Reply::Status { code: status::OK | status::NO_SUCH_FILE, .. } => Ok(()),
            r => Err(unexpected(r)),
        }
    }

    /// Make directory `path` and any missing parents.
    pub fn create_dir_all(&mut self, path: &str) -> io::Result<()> {
        let path = path.trim_end_matches('/');
        if path.is_empty() {
            return Ok(());
        }
        if let Some(attrs) = self.stat(path)? {
            return if attrs.is_dir() {
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path} is a file")))
            };
        }
        if let Some((parent, _)) = path.rsplit_once('/') {
            if !parent.is_empty() {
                self.create_dir_all(parent)?;
            }
        }
        match self.call(Request::Mkdir { path: path.into(), attrs: Attrs::default() })? {
            Reply::Status { code: status::OK, .. } => Ok(()),
            // Someone else made it in the meantime.
            r @ Reply::Status { .. } => match self.stat(path)? {
                Some(a) if a.is_dir() => Ok(()),
                _ => Err(unexpected(r)),
            },
            r => Err(unexpected(r)),
        }
    }

    fn open_handle(&mut self, path: &str, flags: u32) -> io::Result<Vec<u8>> {
        match self.call(Request::Open { path: path.into(), flags, attrs: Attrs::default() })? {
            Reply::Handle { handle, .. } => Ok(handle),
            r => Err(unexpected(r)),
        }
    }

    fn close_handle(&mut self, handle: Vec<u8>) -> io::Result<()> {
        self.expect_ok(Request::Close { handle })
    }

    fn expect_ok(&mut self, req: Request) -> io::Result<()> {
        match self.call(req)? {
            Reply::Status { code: status::OK, .. } => Ok(()),
            r => Err(unexpected(r)),
        }
    }

    /// Send one request and wait for its reply.
    fn call(&mut self, req: Request) -> io::Result<Reply> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.stdin.write_all(&req.encode(id))?;
        self.stdin.flush()?;
        loop {
            let reply = self.recv()?;
            if reply.id() == Some(id) {
                return Ok(reply);
            }
        }
    }

    fn recv(&mut self) -> io::Result<Reply> {
        let mut buf = [0u8; 64 * 1024];
        loop {
            if let Some(reply) = self.decoder.next().map_err(other)? {
                return Ok(reply);
            }
            let n = self.stdout.read(&mut buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the SFTP server closed the connection",
                ));
            }
            self.decoder.feed(&buf[..n]);
        }
    }
}

fn other(e: impl ToString) -> io::Error {
    io::Error::other(e.to_string())
}

/// An `io::Error` for a reply that wasn't the one expected.
fn unexpected(r: Reply) -> io::Error {
    match r {
        Reply::Status { code, message, .. } => {
            let kind = match code {
                status::NO_SUCH_FILE => io::ErrorKind::NotFound,
                status::PERMISSION_DENIED => io::ErrorKind::PermissionDenied,
                status::NO_CONNECTION | status::CONNECTION_LOST => io::ErrorKind::ConnectionAborted,
                status::OP_UNSUPPORTED => io::ErrorKind::Unsupported,
                _ => io::ErrorKind::Other,
            };
            let message = if message.is_empty() { format!("SFTP status {code}") } else { message };
            io::Error::new(kind, message)
        }
        other_reply => other(format!("unexpected SFTP reply {other_reply:?}")),
    }
}
