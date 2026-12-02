# plainwire

Storage for Rust programs that don't run an async runtime.

Many storage libraries are async-only: to read a file over SFTP or put an
object in S3, your program has to start tokio (or async-std, sometimes
both), and that runtime's code ships in your binary whether you wanted it
or not. For a command-line tool that runs one job and exits, that's
threads, startup time and megabytes spent on nothing.

plainwire's crates use plain blocking I/O. No runtime, no extra threads,
no async functions in your code.

> **Status:** early, and not published yet. Everything below works and is
> tested against real servers.

## Crates

| Crate | What it is |
|---|---|
| `plainwire-sftp-proto` | The SFTP protocol (version 3) with no I/O: encode requests, decode replies |
| `plainwire-sftp` | Blocking SFTP over your system's `ssh` (so `~/.ssh/config`, agent and keys just work) |
| `plainwire_opendal` | For [Apache OpenDAL](https://opendal.apache.org): a blocking HTTP transport for its HTTP services (S3, WebDAV, Azure, the cloud drives, …), FTP/FTPS and SFTP backends, and a credential-file reader for reqsign |

## Using it with OpenDAL

OpenDAL's services are async, but they only need an HTTP transport and a
way to wait. plainwire supplies a blocking transport (keep-alive,
`TCP_NODELAY`) and `block_on`, which runs a future on the calling thread
and parks it if it ever has to wait. No runtime, no extra threads:

```rust
plainwire_opendal::install_defaults();          // blocking HTTP + file reader
plainwire_opendal::register_services(opendal_core::OperatorRegistry::get()); // ftp, ftps, sftp

let op = opendal_core::Operator::via_iter("s3", [
    ("bucket".into(), "my-bucket".into()),
    ("region".into(), "eu-west-1".into()),
])?;
plainwire_opendal::block_on(op.write("hello.txt", b"hi".to_vec()))?;
```

The FTP and SFTP backends are one generic OpenDAL service
(`fs::FsService`) over a five-call blocking filesystem trait
(`fs::RemoteFs`); another protocol only needs to implement that trait.

plainwire currently builds on a fork of OpenDAL 0.59.5
(github.com/danhab99/opendal, branch `plainwire/no-runtime-0.59`) with a
few small patches that remove OpenDAL's own leftover ties to tokio.

## Building

Everything builds with [Nix](https://nixos.org):

```bash
nix flake check   # build, test against real servers, check that no runtime crept in
nix develop       # Rust, with every crate supplied by Nix (cargo runs offline)
```

## License

MIT OR Apache-2.0, at your option.
