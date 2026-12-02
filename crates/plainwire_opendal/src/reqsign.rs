//! A blocking file reader for reqsign, which signs requests for S3, Azure,
//! GCS and others and reads credential files such as `~/.aws/credentials`.

use reqsign_core::{Error, FileRead, Result};

/// Reads credential files with `std::fs`. Install it once with
/// `opendal_core::ReqsignFileReader::install_default` (or
/// [`crate::install_defaults`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct StdFileRead;

impl FileRead for StdFileRead {
    async fn file_read(&self, path: &str) -> Result<Vec<u8>> {
        std::fs::read(path).map_err(|e| Error::unexpected(format!("read {path}: {e}")).with_source(e))
    }
}
