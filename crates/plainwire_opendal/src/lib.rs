//! OpenDAL backends and an HTTP transport that need no async runtime.
//!
//! - [`http::BlockingHttpTransport`]: OpenDAL's HTTP services (S3, WebDAV,
//!   Azure, the cloud drives, …) over a blocking HTTP client.
//! - [`ftp`] and [`sftp`]: FTP/FTPS and SFTP places, over blocking clients.
//! - [`reqsign::StdFileRead`]: credential files read with `std::fs`.
//! - [`fs::FsService`]: an OpenDAL service over any blocking remote
//!   filesystem, which the FTP and SFTP backends are built on.
//!
//! Every future these produce does its work with plain blocking I/O and is
//! ready the first time it is polled. Drive OpenDAL with [`block_on`] on
//! your own thread; no runtime, no extra threads.

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

pub mod fs;
#[cfg(feature = "ftp")]
pub mod ftp;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "reqsign")]
pub mod reqsign;
#[cfg(feature = "sftp")]
pub mod sftp;

/// Run `fut` to completion on this thread. If it isn't ready, the thread
/// sleeps until the future wakes it: no busy loop, no runtime, no other
/// thread.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// Register plainwire's own backends (`ftp`, `ftps`, `sftp`) in an OpenDAL
/// registry, such as `OperatorRegistry::get()`.
pub fn register_services(registry: &opendal_core::OperatorRegistry) {
    #[cfg(feature = "ftp")]
    {
        registry.register::<ftp::FtpBuilder>(ftp::FTP_SCHEME);
        registry.register::<ftp::FtpBuilder>(ftp::FTPS_SCHEME);
    }
    #[cfg(feature = "sftp")]
    registry.register::<sftp::SftpBuilder>(sftp::SFTP_SCHEME);
    let _ = registry;
}

/// Make plainwire's blocking pieces OpenDAL's process-wide defaults: the
/// HTTP transport, and the file reader for credential files. Call it once,
/// before building any operator. Later calls change nothing.
pub fn install_defaults() {
    #[cfg(feature = "http")]
    opendal_core::HttpTransporter::install_default(http::BlockingHttpTransport::default());
    #[cfg(feature = "reqsign")]
    opendal_core::ReqsignFileReader::install_default(reqsign::StdFileRead);
}
