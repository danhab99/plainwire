//! The SFTP protocol, version 3 (draft-ietf-secsh-filexfer-02, the version
//! OpenSSH speaks), with no I/O.
//!
//! [`Request::encode`] turns a request into the bytes to send; a
//! [`Decoder`] turns the bytes that come back into [`Reply`]s. Where those
//! bytes travel — a pipe to `ssh`, a socket, a test buffer — and whether the
//! caller blocks or awaits, is up to the driver.

use std::fmt;

/// The protocol version this crate speaks.
pub const VERSION: u32 = 3;

/// Packet types (section 3 of the draft).
mod kind {
    pub const INIT: u8 = 1;
    pub const VERSION: u8 = 2;
    pub const OPEN: u8 = 3;
    pub const CLOSE: u8 = 4;
    pub const READ: u8 = 5;
    pub const WRITE: u8 = 6;
    pub const LSTAT: u8 = 7;
    pub const OPENDIR: u8 = 11;
    pub const READDIR: u8 = 12;
    pub const REMOVE: u8 = 13;
    pub const MKDIR: u8 = 14;
    pub const RMDIR: u8 = 15;
    pub const REALPATH: u8 = 16;
    pub const STAT: u8 = 17;
    pub const RENAME: u8 = 18;
    pub const STATUS: u8 = 101;
    pub const HANDLE: u8 = 102;
    pub const DATA: u8 = 103;
    pub const NAME: u8 = 104;
    pub const ATTRS: u8 = 105;
    pub const EXTENDED: u8 = 200;
    pub const EXTENDED_REPLY: u8 = 201;
}

/// Flags for [`Request::Open`].
pub mod open {
    pub const READ: u32 = 0x01;
    pub const WRITE: u32 = 0x02;
    pub const APPEND: u32 = 0x04;
    pub const CREATE: u32 = 0x08;
    pub const TRUNCATE: u32 = 0x10;
    pub const EXCLUSIVE: u32 = 0x20;
}

/// Status codes in a [`Reply::Status`].
pub mod status {
    pub const OK: u32 = 0;
    pub const EOF: u32 = 1;
    pub const NO_SUCH_FILE: u32 = 2;
    pub const PERMISSION_DENIED: u32 = 3;
    pub const FAILURE: u32 = 4;
    pub const BAD_MESSAGE: u32 = 5;
    pub const NO_CONNECTION: u32 = 6;
    pub const CONNECTION_LOST: u32 = 7;
    pub const OP_UNSUPPORTED: u32 = 8;
}

const ATTR_SIZE: u32 = 0x0000_0001;
const ATTR_UIDGID: u32 = 0x0000_0002;
const ATTR_PERMISSIONS: u32 = 0x0000_0004;
const ATTR_ACMODTIME: u32 = 0x0000_0008;
const ATTR_EXTENDED: u32 = 0x8000_0000;

/// The file type bits of `permissions` (as in `st_mode`).
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

/// A file's attributes. Every field is optional on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attrs {
    pub size: Option<u64>,
    pub uid_gid: Option<(u32, u32)>,
    pub permissions: Option<u32>,
    /// Access and modification time, in seconds since the Unix epoch.
    pub times: Option<(u32, u32)>,
    pub extended: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Attrs {
    pub fn is_dir(&self) -> bool {
        self.permissions.is_some_and(|p| p & S_IFMT == S_IFDIR)
    }

    pub fn is_file(&self) -> bool {
        self.permissions.is_some_and(|p| p & S_IFMT == S_IFREG)
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let mut flags = 0;
        if self.size.is_some() {
            flags |= ATTR_SIZE;
        }
        if self.uid_gid.is_some() {
            flags |= ATTR_UIDGID;
        }
        if self.permissions.is_some() {
            flags |= ATTR_PERMISSIONS;
        }
        if self.times.is_some() {
            flags |= ATTR_ACMODTIME;
        }
        if !self.extended.is_empty() {
            flags |= ATTR_EXTENDED;
        }
        put_u32(out, flags);
        if let Some(size) = self.size {
            put_u64(out, size);
        }
        if let Some((uid, gid)) = self.uid_gid {
            put_u32(out, uid);
            put_u32(out, gid);
        }
        if let Some(p) = self.permissions {
            put_u32(out, p);
        }
        if let Some((a, m)) = self.times {
            put_u32(out, a);
            put_u32(out, m);
        }
        if !self.extended.is_empty() {
            put_u32(out, self.extended.len() as u32);
            for (k, v) in &self.extended {
                put_bytes(out, k);
                put_bytes(out, v);
            }
        }
    }

    fn decode(r: &mut Reader<'_>) -> Result<Attrs, Error> {
        let flags = r.u32()?;
        let mut attrs = Attrs::default();
        if flags & ATTR_SIZE != 0 {
            attrs.size = Some(r.u64()?);
        }
        if flags & ATTR_UIDGID != 0 {
            attrs.uid_gid = Some((r.u32()?, r.u32()?));
        }
        if flags & ATTR_PERMISSIONS != 0 {
            attrs.permissions = Some(r.u32()?);
        }
        if flags & ATTR_ACMODTIME != 0 {
            attrs.times = Some((r.u32()?, r.u32()?));
        }
        if flags & ATTR_EXTENDED != 0 {
            for _ in 0..r.u32()? {
                attrs.extended.push((r.bytes()?.to_vec(), r.bytes()?.to_vec()));
            }
        }
        Ok(attrs)
    }
}

/// One entry of a [`Reply::Name`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    pub filename: Vec<u8>,
    /// An `ls -l` style line; for display only.
    pub longname: Vec<u8>,
    pub attrs: Attrs,
}

/// A request from client to server. Paths and handles are byte strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open { path: Vec<u8>, flags: u32, attrs: Attrs },
    Close { handle: Vec<u8> },
    Read { handle: Vec<u8>, offset: u64, len: u32 },
    Write { handle: Vec<u8>, offset: u64, data: Vec<u8> },
    Lstat { path: Vec<u8> },
    Stat { path: Vec<u8> },
    OpenDir { path: Vec<u8> },
    ReadDir { handle: Vec<u8> },
    Remove { path: Vec<u8> },
    Mkdir { path: Vec<u8>, attrs: Attrs },
    Rmdir { path: Vec<u8> },
    RealPath { path: Vec<u8> },
    Rename { from: Vec<u8>, to: Vec<u8> },
    /// A vendor extension, such as `posix-rename@openssh.com`.
    Extended { name: Vec<u8>, data: Vec<u8> },
}

impl Request {
    /// The packet for this request, tagged with `id`, length prefix included.
    pub fn encode(&self, id: u32) -> Vec<u8> {
        let mut body = Vec::new();
        let kind = match self {
            Request::Open { path, flags, attrs } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, path);
                put_u32(&mut body, *flags);
                attrs.encode(&mut body);
                kind::OPEN
            }
            Request::Close { handle } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, handle);
                kind::CLOSE
            }
            Request::Read { handle, offset, len } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, handle);
                put_u64(&mut body, *offset);
                put_u32(&mut body, *len);
                kind::READ
            }
            Request::Write { handle, offset, data } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, handle);
                put_u64(&mut body, *offset);
                put_bytes(&mut body, data);
                kind::WRITE
            }
            Request::Lstat { path } => path_request(&mut body, id, path, kind::LSTAT),
            Request::Stat { path } => path_request(&mut body, id, path, kind::STAT),
            Request::OpenDir { path } => path_request(&mut body, id, path, kind::OPENDIR),
            Request::ReadDir { handle } => path_request(&mut body, id, handle, kind::READDIR),
            Request::Remove { path } => path_request(&mut body, id, path, kind::REMOVE),
            Request::Mkdir { path, attrs } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, path);
                attrs.encode(&mut body);
                kind::MKDIR
            }
            Request::Rmdir { path } => path_request(&mut body, id, path, kind::RMDIR),
            Request::RealPath { path } => path_request(&mut body, id, path, kind::REALPATH),
            Request::Rename { from, to } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, from);
                put_bytes(&mut body, to);
                kind::RENAME
            }
            Request::Extended { name, data } => {
                put_u32(&mut body, id);
                put_bytes(&mut body, name);
                body.extend_from_slice(data);
                kind::EXTENDED
            }
        };
        frame(kind, &body)
    }
}

fn path_request(body: &mut Vec<u8>, id: u32, path: &[u8], kind: u8) -> u8 {
    put_u32(body, id);
    put_bytes(body, path);
    kind
}

/// The first packet a client sends.
pub fn init() -> Vec<u8> {
    let mut body = Vec::new();
    put_u32(&mut body, VERSION);
    frame(kind::INIT, &body)
}

/// The data of a `posix-rename@openssh.com` request: rename, replacing the
/// target if it exists.
pub fn posix_rename(from: &[u8], to: &[u8]) -> Request {
    let mut data = Vec::new();
    put_bytes(&mut data, from);
    put_bytes(&mut data, to);
    Request::Extended { name: b"posix-rename@openssh.com".to_vec(), data }
}

/// A reply from server to client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The answer to [`init`]: the server's version and the extensions it
    /// offers (name, data).
    Version { version: u32, extensions: Vec<(Vec<u8>, Vec<u8>)> },
    Status { id: u32, code: u32, message: String },
    Handle { id: u32, handle: Vec<u8> },
    Data { id: u32, data: Vec<u8> },
    Name { id: u32, names: Vec<Name> },
    Attrs { id: u32, attrs: Attrs },
    ExtendedReply { id: u32, data: Vec<u8> },
}

impl Reply {
    /// The request this answers (`None` for [`Reply::Version`]).
    pub fn id(&self) -> Option<u32> {
        match self {
            Reply::Version { .. } => None,
            Reply::Status { id, .. }
            | Reply::Handle { id, .. }
            | Reply::Data { id, .. }
            | Reply::Name { id, .. }
            | Reply::Attrs { id, .. }
            | Reply::ExtendedReply { id, .. } => Some(*id),
        }
    }
}

/// The largest packet a [`Decoder`] accepts. OpenSSH sends at most 256 KiB.
pub const MAX_PACKET: usize = 1 << 24;

/// Turns the bytes a server sends into [`Reply`]s, however they arrive.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add bytes received from the server.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next complete reply, or `None` until more bytes are fed.
    pub fn next(&mut self) -> Result<Option<Reply>, Error> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes(self.buf[..4].try_into().unwrap()) as usize;
        if len == 0 || len > MAX_PACKET {
            return Err(Error(format!("bad packet length {len}")));
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let packet: Vec<u8> = self.buf.drain(..4 + len).skip(4).collect();
        decode_reply(&packet).map(Some)
    }
}

fn decode_reply(packet: &[u8]) -> Result<Reply, Error> {
    let mut r = Reader { buf: packet };
    let kind = r.u8()?;
    let reply = match kind {
        kind::VERSION => {
            let version = r.u32()?;
            let mut extensions = Vec::new();
            while !r.buf.is_empty() {
                extensions.push((r.bytes()?.to_vec(), r.bytes()?.to_vec()));
            }
            Reply::Version { version, extensions }
        }
        kind::STATUS => {
            let id = r.u32()?;
            let code = r.u32()?;
            // Some servers omit the message and language tag.
            let message = if r.buf.is_empty() {
                String::new()
            } else {
                String::from_utf8_lossy(r.bytes()?).into_owned()
            };
            Reply::Status { id, code, message }
        }
        kind::HANDLE => Reply::Handle { id: r.u32()?, handle: r.bytes()?.to_vec() },
        kind::DATA => Reply::Data { id: r.u32()?, data: r.bytes()?.to_vec() },
        kind::NAME => {
            let id = r.u32()?;
            let count = r.u32()?;
            let mut names = Vec::with_capacity(count.min(1024) as usize);
            for _ in 0..count {
                names.push(Name {
                    filename: r.bytes()?.to_vec(),
                    longname: r.bytes()?.to_vec(),
                    attrs: Attrs::decode(&mut r)?,
                });
            }
            Reply::Name { id, names }
        }
        kind::ATTRS => Reply::Attrs { id: r.u32()?, attrs: Attrs::decode(&mut r)? },
        kind::EXTENDED_REPLY => Reply::ExtendedReply { id: r.u32()?, data: r.buf.to_vec() },
        other => return Err(Error(format!("unexpected packet type {other}"))),
    };
    Ok(reply)
}

/// A malformed or unexpected packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SFTP protocol error: {}", self.0)
    }
}

impl std::error::Error for Error {}

struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.buf.len() < n {
            return Err(Error("packet ends early".into()));
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    put_u32(&mut out, body.len() as u32 + 1);
    out.push(kind);
    out.extend_from_slice(body);
    out
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_is_type_1_version_3() {
        assert_eq!(init(), [0, 0, 0, 5, 1, 0, 0, 0, 3]);
    }

    #[test]
    fn a_request_is_length_type_id_and_fields() {
        let p = Request::Stat { path: b"/a".to_vec() }.encode(7);
        assert_eq!(p, [0, 0, 0, 11, 17, 0, 0, 0, 7, 0, 0, 0, 2, b'/', b'a']);
    }

    #[test]
    fn replies_decode_across_split_reads() {
        // NAME with one entry: a directory.
        let mut body = vec![kind::NAME];
        put_u32(&mut body, 9);
        put_u32(&mut body, 1);
        put_bytes(&mut body, b"dir");
        put_bytes(&mut body, b"drwx dir");
        Attrs { size: Some(4096), permissions: Some(0o040755), ..Default::default() }
            .encode(&mut body);
        let mut packet = Vec::new();
        put_u32(&mut packet, body.len() as u32);
        packet.extend_from_slice(&body);

        let mut d = Decoder::new();
        for b in &packet[..packet.len() - 1] {
            d.feed(std::slice::from_ref(b));
            assert_eq!(d.next().unwrap(), None);
        }
        d.feed(&packet[packet.len() - 1..]);
        match d.next().unwrap().unwrap() {
            Reply::Name { id: 9, names } => {
                assert_eq!(names.len(), 1);
                assert_eq!(names[0].filename, b"dir");
                assert!(names[0].attrs.is_dir());
                assert_eq!(names[0].attrs.size, Some(4096));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(d.next().unwrap(), None);
    }

    #[test]
    fn a_truncated_packet_is_an_error_not_a_panic() {
        let mut d = Decoder::new();
        d.feed(&[0, 0, 0, 2, kind::HANDLE, 0]);
        assert!(d.next().is_err());
    }
}
