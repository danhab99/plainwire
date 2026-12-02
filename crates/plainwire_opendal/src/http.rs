//! A blocking HTTP transport for OpenDAL's HTTP services (S3, WebDAV, the
//! cloud drives, …), on ureq: no async runtime.
//!
//! Connections are kept alive and reused between requests (up to three
//! idle per host), and `TCP_NODELAY` is set, so small requests aren't held
//! back by Nagle's algorithm. Redirects are followed, as OpenDAL requires.

use std::io::Read;

use futures::stream;
use http::{Request, Response};
use opendal_core::*;

/// The blocking transport. Install it once with
/// [`HttpTransporter::install_default`] (or [`crate::install_defaults`]).
#[derive(Debug, Clone)]
pub struct BlockingHttpTransport {
    agent: ureq::Agent,
}

impl Default for BlockingHttpTransport {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            // OpenDAL reads the status itself.
            .http_status_as_error(false)
            // WebDAV uses PROPFIND, MKCOL, MOVE, …
            .allow_non_standard_methods(true)
            .no_delay(true)
            .max_redirects(10)
            .build();
        Self { agent: config.into() }
    }
}

/// Methods that carry a body, even an empty one (with Content-Length: 0).
fn sends_body(method: &http::Method) -> bool {
    !matches!(method.as_str(), "GET" | "HEAD" | "DELETE" | "OPTIONS" | "TRACE")
}

impl BlockingHttpTransport {
    fn send(&self, req: Request<Buffer>) -> Result<Response<HttpBody>> {
        let uri = req.uri().clone();
        let is_head = req.method() == http::Method::HEAD;
        let (parts, body) = req.into_parts();
        let body = body.to_vec();

        let result = if body.is_empty() && !sends_body(&parts.method) {
            self.agent.run(Request::from_parts(parts, ()))
        } else {
            self.agent.run(Request::from_parts(parts, body))
        };
        let resp = result.map_err(|e| {
            let temporary = matches!(e, ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed);
            Error::new(ErrorKind::Unexpected, "send http request")
                .with_operation("plainwire::http::send")
                .with_context("url", uri.to_string())
                .with_temporary(temporary)
                .set_source(e)
        })?;

        let (mut parts, body) = resp.into_parts();
        let bytes = if is_head {
            Vec::new()
        } else {
            let mut bytes = Vec::new();
            body.into_reader().read_to_end(&mut bytes).map_err(|e| {
                Error::new(ErrorKind::Unexpected, "read data from http response")
                    .with_operation("plainwire::http::send")
                    .with_context("url", uri.to_string())
                    .with_temporary(true)
                    .set_source(e)
            })?;
            bytes
        };
        // Keep the request's URI on the response, as OpenDAL's own
        // transport does, for services that resolve redirects against it.
        parts.extensions.insert(uri);
        let size = (!is_head).then_some(bytes.len() as u64);
        let body = HttpBody::new(stream::iter([Ok(Buffer::from(bytes))]), size);
        Ok(Response::from_parts(parts, body))
    }
}

impl HttpTransport for BlockingHttpTransport {
    async fn fetch(&self, req: Request<Buffer>) -> Result<Response<HttpBody>> {
        self.send(req)
    }
}
