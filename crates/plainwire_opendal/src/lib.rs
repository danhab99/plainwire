//! Blocking backends for [Apache OpenDAL](https://opendal.apache.org) that
//! need no async runtime.
//!
//! Each backend implements only OpenDAL's blocking interface, using plain
//! blocking I/O. Its async methods keep OpenDAL's defaults, which report
//! "unsupported", so no runtime is ever needed and no runtime code is
//! linked in. Use them through [`opendal::BlockingOperator`].
//!
//! Nothing here yet: `tests/external_backend.rs` proves the approach.
