//! Against OpenSSH's real sftp-server, run directly (no ssh needed). The
//! Nix check sets PLAINWIRE_SFTP_SERVER; without it these tests are skipped.

use std::process::Command;

use plainwire_sftp::Sftp;

fn server() -> Option<Command> {
    let path = std::env::var_os("PLAINWIRE_SFTP_SERVER")?;
    Some(Command::new(path))
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "plainwire-sftp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn files_go_in_and_come_back_out() {
    let Some(cmd) = server() else {
        eprintln!("skipped: set PLAINWIRE_SFTP_SERVER to OpenSSH's sftp-server");
        return;
    };
    let dir = tempdir();
    let root = dir.to_str().unwrap();
    let mut s = Sftp::spawn(cmd).unwrap();

    let big: Vec<u8> = (0..1_000_000u64).map(|i| (i * 7919 % 251) as u8).collect();
    s.write(&format!("{root}/objects/ab/cd/ef"), &big).unwrap();
    s.write(&format!("{root}/config"), b"one").unwrap();
    s.write(&format!("{root}/config"), b"two").unwrap();

    assert_eq!(s.read(&format!("{root}/objects/ab/cd/ef"), 0, None).unwrap(), big);
    assert_eq!(s.read(&format!("{root}/objects/ab/cd/ef"), 1000, Some(10)).unwrap(), big[1000..1010]);
    assert_eq!(s.read(&format!("{root}/config"), 0, None).unwrap(), b"two");
    assert_eq!(std::fs::read(dir.join("config")).unwrap(), b"two");

    let attrs = s.stat(&format!("{root}/objects/ab/cd/ef")).unwrap().unwrap();
    assert!(attrs.is_file());
    assert_eq!(attrs.size, Some(1_000_000));
    assert!(s.stat(&format!("{root}/objects")).unwrap().unwrap().is_dir());
    assert!(s.stat(&format!("{root}/nope")).unwrap().is_none());

    let mut names: Vec<_> = s.read_dir(root).unwrap().into_iter().map(|e| e.name).collect();
    names.sort();
    assert_eq!(names, ["config", "objects"], "no temporary files left behind");

    s.remove(&format!("{root}/config")).unwrap();
    s.remove(&format!("{root}/config")).unwrap();
    assert!(s.stat(&format!("{root}/config")).unwrap().is_none());

    let err = s.read(&format!("{root}/missing"), 0, None).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    assert!(s.is_alive());

    std::fs::remove_dir_all(&dir).unwrap();
}
