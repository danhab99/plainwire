# plainwire

Storage for Rust programs that don't run an async runtime.

Many storage libraries are async-only: to read a file over SFTP or put an
object in S3, your program has to start tokio (or async-std, sometimes
both), and that runtime's code ships in your binary whether you wanted it
or not. For a command-line tool that runs one job and exits, that's
threads, startup time and megabytes spent on nothing.

plainwire's crates use plain blocking I/O. No runtime, no extra threads,
no async functions in your code.

> **Status:** early. Nothing is published yet. `plainwire_opendal`
> currently holds the proof that the approach works (see below).

## Crates

| Crate | What it is | Status |
|---|---|---|
| `plainwire_opendal` | Blocking backends for [Apache OpenDAL](https://opendal.apache.org) | proof of approach |
| `plainwire-sftp-proto` | The SFTP protocol, with no I/O ("sans-I/O") | planned |
| `plainwire-sftp` | Blocking SFTP over your system's `ssh` | planned |
| `plainwire-ftp` | Blocking FTP/FTPS | planned |
| `plainwire-http` | A blocking HTTP client for OpenDAL's HTTP backends | planned |

## Using it with OpenDAL

OpenDAL lets backends be written outside its own crate. A plainwire
backend implements only OpenDAL's blocking interface, so you use it
through `BlockingOperator`:

```rust
let op = opendal::Operator::new(builder)?.finish().blocking();
op.write("hello.txt", b"hi".to_vec())?;
```

`crates/plainwire_opendal/tests/external_backend.rs` proves this against
OpenDAL 0.52: an outside, blocking-only backend that writes, reads, stats,
lists and deletes, with no thread created along the way.

## Building

Everything builds with [Nix](https://nixos.org):

```bash
nix flake check   # build, test, and check that no runtime crept in
nix develop       # Rust, with every crate supplied by Nix (cargo runs offline)
```

## License

MIT OR Apache-2.0, at your option.
