//! An OpenDAL service over any remote filesystem reached with blocking
//! calls.
//!
//! A protocol (FTP, SFTP, …) implements [`RemoteFs`]: stat, read, write,
//! list, remove. [`FsService`] turns that into an OpenDAL service. Its
//! futures do their work with plain blocking I/O, so each one is ready the
//! first time it is polled: drive them with [`crate::block_on`], not with an
//! async runtime, whose threads they would block.

use std::fmt::Debug;
use std::io;
use std::sync::Arc;

use opendal_core::raw::*;
use opendal_core::*;

/// What a [`RemoteFs`] knows about a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub dir: bool,
    pub size: u64,
}

/// A filesystem reached with blocking calls. Paths are relative to the
/// place's root, `/`-separated, with no leading or trailing `/` (`""` is the
/// root itself).
pub trait RemoteFs: Send + Sync + Debug + 'static {
    /// What is at `path`; `None` if nothing is.
    fn stat(&self, path: &str) -> io::Result<Option<Stat>>;
    /// `len` bytes of the file at `path` from `offset`, or to its end.
    fn read(&self, path: &str, offset: u64, len: Option<u64>) -> io::Result<Vec<u8>>;
    /// Replace the file at `path` with `data`, making missing directories.
    fn write(&self, path: &str, data: &[u8]) -> io::Result<()>;
    /// Remove the file at `path`; not an error if it isn't there.
    fn remove(&self, path: &str) -> io::Result<()>;
    /// Remove the empty directory at `path`.
    fn remove_dir(&self, path: &str) -> io::Result<()>;
    /// The entries of directory `dir` (name, stat); `NotFound` if missing.
    fn list(&self, dir: &str) -> io::Result<Vec<(String, Stat)>>;
    /// Make directory `path` and any missing parents.
    fn create_dir(&self, path: &str) -> io::Result<()>;
}

/// An OpenDAL service over a [`RemoteFs`].
#[derive(Debug)]
pub struct FsService<F: RemoteFs> {
    fs: Arc<F>,
    info: ServiceInfo,
}

impl<F: RemoteFs> Clone for FsService<F> {
    fn clone(&self) -> Self {
        Self { fs: self.fs.clone(), info: self.info.clone() }
    }
}

impl<F: RemoteFs> FsService<F> {
    /// `scheme` and `root` describe the place to OpenDAL; `name` labels it
    /// (a host, say).
    pub fn new(scheme: &'static str, root: &str, name: &str, fs: F) -> Self {
        Self { fs: Arc::new(fs), info: ServiceInfo::new(scheme, root, name) }
    }
}

/// `dir/name/` → `dir/name`.
fn rel(path: &str) -> &str {
    path.trim_matches('/')
}

/// An `io::Error` as OpenDAL sees it.
pub fn to_error(e: io::Error, op: &'static str, path: &str) -> Error {
    let kind = match e.kind() {
        io::ErrorKind::NotFound => ErrorKind::NotFound,
        io::ErrorKind::PermissionDenied => ErrorKind::PermissionDenied,
        io::ErrorKind::AlreadyExists => ErrorKind::AlreadyExists,
        io::ErrorKind::Unsupported => ErrorKind::Unsupported,
        _ => ErrorKind::Unexpected,
    };
    let temporary = matches!(
        e.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::Interrupted
    );
    Error::new(kind, e.to_string())
        .with_operation(op)
        .with_context("path", path)
        .with_temporary(temporary)
        .set_source(e)
}

fn meta(stat: Stat) -> Metadata {
    if stat.dir { MetadataBuilder::dir().build() } else { MetadataBuilder::file(stat.size).build() }
}

impl<F: RemoteFs> Service for FsService<F> {
    type Reader = oio::StreamReader<FsReader<F>>;
    type Writer = FsWriter<F>;
    type Lister = VecLister;
    type Deleter = oio::OneShotDeleter<FsDeleter<F>>;
    type Copier = ();
    type Composer = ();

    fn info(&self) -> ServiceInfo {
        self.info.clone()
    }

    fn capability(&self) -> Capability {
        Capability {
            stat: true,
            read: true,
            write: true,
            write_can_empty: true,
            delete: true,
            list: true,
            list_with_recursive: true,
            create_dir: true,
            ..Default::default()
        }
    }

    async fn create_dir(&self, _: &OperationContext, path: &str, _: OpCreateDir) -> Result<RpCreateDir> {
        self.fs.create_dir(rel(path)).map_err(|e| to_error(e, "create_dir", path))?;
        Ok(RpCreateDir::default())
    }

    async fn stat(&self, _: &OperationContext, path: &str, _: OpStat) -> Result<RpStat> {
        let p = rel(path);
        if p.is_empty() {
            return Ok(RpStat::new(MetadataBuilder::dir().build()));
        }
        match self.fs.stat(p).map_err(|e| to_error(e, "stat", path))? {
            // A path ending in `/` asks for a directory.
            Some(s) if s.dir || !path.ends_with('/') => Ok(RpStat::new(meta(s))),
            _ => Err(Error::new(ErrorKind::NotFound, "nothing is there").with_context("path", path)),
        }
    }

    fn read(&self, _: &OperationContext, path: &str, _: OpRead) -> Result<Self::Reader> {
        Ok(oio::StreamReader::new(FsReader { fs: self.fs.clone(), path: rel(path).to_string() }))
    }

    fn write(&self, _: &OperationContext, path: &str, _: OpWrite) -> Result<Self::Writer> {
        Ok(FsWriter { fs: self.fs.clone(), path: rel(path).to_string(), buf: Vec::new() })
    }

    fn delete(&self, _: &OperationContext) -> Result<Self::Deleter> {
        Ok(oio::OneShotDeleter::new(FsDeleter { fs: self.fs.clone() }))
    }

    fn list(&self, _: &OperationContext, path: &str, args: OpList) -> Result<Self::Lister> {
        let dir = rel(path);
        let mut out = Vec::new();
        match walk(&*self.fs, dir, args.recursive(), &mut out) {
            Ok(()) => {}
            // A directory that isn't there lists as empty.
            Err(e) if e.kind() == io::ErrorKind::NotFound => out.clear(),
            Err(e) => return Err(to_error(e, "list", path)),
        }
        Ok(VecLister(out.into_iter()))
    }

    fn copy(&self, _: &OperationContext, _: &str, _: &str, _: OpCopy) -> Result<Self::Copier> {
        Err(Error::new(ErrorKind::Unsupported, "operation is not supported"))
    }

    async fn rename(&self, _: &OperationContext, _: &str, _: &str, _: OpRename) -> Result<RpRename> {
        Err(Error::new(ErrorKind::Unsupported, "operation is not supported"))
    }

    async fn presign(&self, _: &OperationContext, _: &str, _: OpPresign) -> Result<RpPresign> {
        Err(Error::new(ErrorKind::Unsupported, "operation is not supported"))
    }
}

fn walk<F: RemoteFs>(fs: &F, dir: &str, deep: bool, out: &mut Vec<oio::Entry>) -> io::Result<()> {
    for (name, stat) in fs.list(dir)? {
        let path = if dir.is_empty() { name } else { format!("{dir}/{name}") };
        if stat.dir {
            out.push(oio::Entry::new(&format!("{path}/"), meta(stat)));
            if deep {
                walk(fs, &path, true, out)?;
            }
        } else {
            out.push(oio::Entry::new(&path, meta(stat)));
        }
    }
    Ok(())
}

pub struct FsReader<F: RemoteFs> {
    fs: Arc<F>,
    path: String,
}

impl<F: RemoteFs> oio::StreamRead for FsReader<F> {
    async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
        let path = self.path.as_str();
        let (offset, len) = if range.is_suffix() {
            let size = match self.fs.stat(path).map_err(|e| to_error(e, "read", path))? {
                Some(s) if !s.dir => s.size,
                _ => return Err(Error::new(ErrorKind::NotFound, "no file there").with_context("path", path)),
            };
            let want = range.size().unwrap_or(0).min(size);
            (size - want, Some(want))
        } else {
            (range.offset(), range.size())
        };
        let data = self.fs.read(path, offset, len).map_err(|e| to_error(e, "read", path))?;
        let meta = MetadataBuilder::file(offset + data.len() as u64).build();
        Ok((RpRead::new(meta), Box::new(Buffer::from(data)) as Box<dyn oio::ReadStreamDyn>))
    }
}

pub struct FsWriter<F: RemoteFs> {
    fs: Arc<F>,
    path: String,
    buf: Vec<u8>,
}

impl<F: RemoteFs> oio::Write for FsWriter<F> {
    async fn write(&mut self, bs: Buffer) -> Result<()> {
        for chunk in bs {
            self.buf.extend_from_slice(&chunk);
        }
        Ok(())
    }

    async fn close(&mut self) -> Result<Metadata> {
        let data = std::mem::take(&mut self.buf);
        self.fs.write(&self.path, &data).map_err(|e| to_error(e, "write", &self.path))?;
        Ok(MetadataBuilder::file(data.len() as u64).build())
    }

    async fn abort(&mut self) -> Result<()> {
        self.buf.clear();
        Ok(())
    }
}

pub struct FsDeleter<F: RemoteFs> {
    fs: Arc<F>,
}

impl<F: RemoteFs> oio::OneShotDelete for FsDeleter<F> {
    async fn delete_once(&self, path: String, _: OpDelete) -> Result<()> {
        let result = if path.ends_with('/') { self.fs.remove_dir(rel(&path)) } else { self.fs.remove(rel(&path)) };
        match result {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(to_error(e, "delete", &path)),
            _ => Ok(()),
        }
    }
}

/// A listing gathered up front.
pub struct VecLister(std::vec::IntoIter<oio::Entry>);

impl oio::List for VecLister {
    async fn next(&mut self) -> Result<Option<oio::Entry>> {
        Ok(self.0.next())
    }
}
