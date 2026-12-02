//! Proof of plainwire's approach, against OpenDAL 0.52:
//!
//! 1. A backend written outside OpenDAL plugs into an `Operator`.
//! 2. It works implementing only the blocking interface (no async code).
//! 3. Using it starts no runtime: no thread is created.
//!
//! The backend is a map in memory, the smallest thing that stores files.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use opendal::raw::*;
use opendal::*;
use serde::{Deserialize, Serialize};

type Files = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct ProofConfig {}

impl Configurator for ProofConfig {
    type Builder = ProofBuilder;
    fn into_builder(self) -> ProofBuilder {
        ProofBuilder
    }
}

#[derive(Debug, Default)]
struct ProofBuilder;

impl Builder for ProofBuilder {
    const SCHEME: Scheme = Scheme::Custom("plainwire-proof");
    type Config = ProofConfig;

    fn build(self) -> Result<impl Access> {
        Ok(ProofBackend { files: Files::default() })
    }
}

#[derive(Debug)]
struct ProofBackend {
    files: Files,
}

impl Access for ProofBackend {
    // The async side keeps OpenDAL's "unsupported" defaults.
    type Reader = ();
    type Writer = ();
    type Lister = ();
    type Deleter = ();
    type BlockingReader = Buffer;
    type BlockingWriter = ProofWriter;
    type BlockingLister = ProofLister;
    type BlockingDeleter = oio::OneShotDeleter<ProofDeleter>;

    fn info(&self) -> Arc<AccessorInfo> {
        let mut info = AccessorInfo::default();
        info.set_scheme(Scheme::Custom("plainwire-proof"))
            .set_root("/")
            .set_native_capability(Capability {
                stat: true,
                stat_has_content_length: true,
                read: true,
                write: true,
                write_can_empty: true,
                delete: true,
                list: true,
                blocking: true,
                ..Default::default()
            });
        info.into()
    }

    fn blocking_stat(&self, path: &str, _: OpStat) -> Result<RpStat> {
        if path.ends_with('/') {
            return Ok(RpStat::new(Metadata::new(EntryMode::DIR)));
        }
        let files = self.files.lock().unwrap();
        let data = files
            .get(path)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "no such file"))?;
        let mut meta = Metadata::new(EntryMode::FILE);
        meta.set_content_length(data.len() as u64);
        Ok(RpStat::new(meta))
    }

    fn blocking_read(&self, path: &str, args: OpRead) -> Result<(RpRead, Buffer)> {
        let files = self.files.lock().unwrap();
        let data = files
            .get(path)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "no such file"))?;
        let range = args.range();
        let start = range.offset() as usize;
        let end = match range.size() {
            Some(n) => (start + n as usize).min(data.len()),
            None => data.len(),
        };
        Ok((RpRead::new(), Buffer::from(data[start..end].to_vec())))
    }

    fn blocking_write(&self, path: &str, _: OpWrite) -> Result<(RpWrite, ProofWriter)> {
        let writer = ProofWriter {
            files: self.files.clone(),
            path: path.to_string(),
            data: Vec::new(),
        };
        Ok((RpWrite::new(), writer))
    }

    fn blocking_delete(&self) -> Result<(RpDelete, Self::BlockingDeleter)> {
        let deleter = ProofDeleter { files: self.files.clone() };
        Ok((RpDelete::default(), oio::OneShotDeleter::new(deleter)))
    }

    fn blocking_list(&self, path: &str, _: OpList) -> Result<(RpList, ProofLister)> {
        let files = self.files.lock().unwrap();
        let entries = files
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, data)| {
                let mut meta = Metadata::new(EntryMode::FILE);
                meta.set_content_length(data.len() as u64);
                oio::Entry::new(name, meta)
            })
            .collect::<Vec<_>>();
        Ok((RpList::default(), ProofLister { entries: entries.into_iter() }))
    }
}

struct ProofWriter {
    files: Files,
    path: String,
    data: Vec<u8>,
}

impl oio::BlockingWrite for ProofWriter {
    fn write(&mut self, bs: Buffer) -> Result<()> {
        self.data.extend_from_slice(&bs.to_vec());
        Ok(())
    }

    fn close(&mut self) -> Result<Metadata> {
        let data = std::mem::take(&mut self.data);
        let mut meta = Metadata::new(EntryMode::FILE);
        meta.set_content_length(data.len() as u64);
        self.files.lock().unwrap().insert(self.path.clone(), data);
        Ok(meta)
    }
}

struct ProofLister {
    entries: std::vec::IntoIter<oio::Entry>,
}

impl oio::BlockingList for ProofLister {
    fn next(&mut self) -> Result<Option<oio::Entry>> {
        Ok(self.entries.next())
    }
}

struct ProofDeleter {
    files: Files,
}

impl oio::BlockingOneShotDelete for ProofDeleter {
    fn blocking_delete_once(&self, path: String, _: OpDelete) -> Result<()> {
        self.files.lock().unwrap().remove(&path);
        Ok(())
    }
}

/// The names of this process's threads right now (Linux).
fn threads() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/proc/self/task")
        .unwrap()
        .map(|t| {
            let comm = t.unwrap().path().join("comm");
            std::fs::read_to_string(comm).unwrap_or_default().trim().to_string()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn an_outside_backend_works_blocking_with_no_runtime() {
    let before = threads();

    let op = Operator::new(ProofBuilder).unwrap().finish().blocking();

    op.write("objects/ab/cdef", b"hello".to_vec()).unwrap();
    op.write("objects/12/3456", vec![7u8; 100_000]).unwrap();

    assert_eq!(op.read("objects/ab/cdef").unwrap().to_vec(), b"hello");
    assert_eq!(op.read_with("objects/12/3456").range(10..20).call().unwrap().len(), 10);
    assert_eq!(op.stat("objects/12/3456").unwrap().content_length(), 100_000);
    assert!(op.exists("objects/ab/cdef").unwrap());
    assert!(!op.exists("objects/zz/none").unwrap());

    let mut listed: Vec<String> = op
        .list_with("objects/")
        .recursive(true)
        .call()
        .unwrap()
        .into_iter()
        // OpenDAL lists the directory itself too; compare the files.
        .filter(|e| e.metadata().is_file())
        .map(|e| e.path().to_string())
        .collect();
    listed.sort();
    assert_eq!(listed, ["objects/12/3456", "objects/ab/cdef"]);

    op.delete("objects/ab/cdef").unwrap();
    assert!(!op.exists("objects/ab/cdef").unwrap());

    // A runtime would have started worker threads by now.
    assert_eq!(threads(), before, "using the backend created threads");
}
