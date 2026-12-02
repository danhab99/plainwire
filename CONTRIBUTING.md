# Contributing to plainwire

## The rules

**No async runtime, ever.** No crate here may depend, as a normal
dependency, on an async runtime or an async network stack: tokio's
runtime features, async-std, smol, hyper, reqwest, mio. tokio's `sync`
types are fine; they run anywhere. `nix flake check` enforces this with
the `noRuntime` check.

**Protocols are sans-I/O.** A protocol crate (`*-proto`) encodes and
decodes messages and tracks state. It never touches a socket, a process
or a clock. A driver crate puts it on real I/O: blocking `std::net` or
`std::process`. Anyone can write an async driver over the same core
without forking the protocol.

**OpenDAL stays at arm's length.** OpenDAL is pre-1.0 and its backend
interface ("raw API") may change between minor versions. Only
`plainwire_opendal` depends on it. Protocol and driver crates never do, so
they can reach 1.0 and stay there.

**Blocking backends only implement the blocking interface.** Their async
methods keep OpenDAL's "unsupported" defaults, so no async code from them
is linked in.

**Everything through Nix.** Dependencies come from `Cargo.lock` via the
flake; the dev shell's cargo runs offline. Changing a dependency's version
is the one step that asks crates.io, done deliberately:
`nix shell nixpkgs#cargo -c cargo update -p <crate>`.

**Real servers in tests.** Integration tests run against real servers
(OpenSSH's sftp-server, vsftpd, an S3 server) inside the Nix sandbox, not
mocks.

## Real servers

The integration tests run against rclone (serving S3 and FTP) and
OpenSSH's sftp-server, which the Nix check provides through
`PLAINWIRE_RCLONE` and `PLAINWIRE_SFTP_SERVER`. Without them, those tests
are skipped.

## Releases

Each crate has its own version and is published on its own, tagged
`<crate>-v<version>`.
