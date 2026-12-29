//! The only module in this crate that touches the filesystem.
//!
//! Every file a syntax command reads or writes goes through these functions,
//! which check the session's [`FileAccess`](stubhead_core::FileAccess) policy
//! first. That is what keeps the hosted workbench (`stubhead run --data`) and
//! the CLI licence gate from being bypassed by a command nobody thought to put
//! on a blocklist. A test below fails if any other module in `src/` opens a
//! file directly.

use std::path::Path;

use stubhead_core::{Dataset, Error, FileOp, Result, Session};

/// System-file compression for `SAVE` (`/UNCOMPRESSED`, `/COMPRESSED`, `/ZCOMPRESSED`).
pub(crate) use stubhead_sav::Compression;

/// `Ok` when the session's policy allows `op` on `path`.
pub(crate) fn check(session: &Session, op: FileOp, path: impl AsRef<Path>) -> Result<()> {
    session.file_access.check(op, path.as_ref())
}

/// Read an SPSS system or portable file.
pub(crate) fn read_sav(session: &Session, path: impl AsRef<Path>) -> Result<Dataset> {
    let path = path.as_ref();
    check(session, FileOp::Read, path)?;
    stubhead_sav::read_path(path)
}

/// Write an SPSS system file.
pub(crate) fn write_sav(session: &Session, path: impl AsRef<Path>, ds: &Dataset) -> Result<()> {
    let path = path.as_ref();
    check(session, FileOp::Write, path)?;
    stubhead_sav::write_path(path, ds)
}

/// The compression `SAVE` uses when no subcommand asks for one: zlib for a
/// `.zsav` name, otherwise uncompressed, which every reader accepts.
pub(crate) fn default_compression(path: impl AsRef<Path>) -> Compression {
    match path.as_ref().extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("zsav") => Compression::Zlib,
        _ => Compression::None,
    }
}

/// Write an SPSS system file with the given compression, whatever the file's
/// extension (`SAVE OUTFILE='x.por'` still writes a system file, as SPSS does).
pub(crate) fn write_system_file(
    session: &Session,
    path: impl AsRef<Path>,
    ds: &Dataset,
    compression: Compression,
) -> Result<()> {
    let path = path.as_ref();
    check(session, FileOp::Write, path)?;
    let bytes = stubhead_sav::write_bytes_with(ds, compression)?;
    std::fs::write(path, bytes).map_err(|source| Error::Io {
        context: format!("writing {}", path.display()),
        source,
    })
}

/// Write an SPSS portable file.
pub(crate) fn write_por(session: &Session, path: impl AsRef<Path>, ds: &Dataset) -> Result<()> {
    let path = path.as_ref();
    check(session, FileOp::Write, path)?;
    stubhead_sav::write_por_path(path, ds)
}

/// Write a file, or stop if it exists and the command didn't say it may be
/// replaced. The policy is checked first, so a hosted run can't use this to ask
/// whether a file exists.
pub(crate) fn write_bytes(
    session: &Session,
    path: impl AsRef<Path>,
    bytes: &[u8],
    replace: bool,
) -> Result<()> {
    let path = path.as_ref();
    check(session, FileOp::Write, path)?;
    if !replace && path.exists() {
        return Err(Error::semantic(format!(
            "Output file `{}' exists but REPLACE was not specified.",
            path.display()
        )));
    }
    std::fs::write(path, bytes).map_err(|source| Error::Io {
        context: format!("writing {}", path.display()),
        source,
    })
}

/// Whether a file the command may write is already there. The policy is checked
/// first, as in [`write_bytes`].
pub(crate) fn exists(session: &Session, path: impl AsRef<Path>) -> Result<bool> {
    check(session, FileOp::Write, &path)?;
    Ok(path.as_ref().exists())
}

/// Put new contents in an existing file. They are written next to it and then
/// moved over it, so a full disk can't leave the user with half a file.
pub(crate) fn swap_bytes(session: &Session, path: impl AsRef<Path>, bytes: &[u8]) -> Result<()> {
    let path = path.as_ref();
    check(session, FileOp::Write, path)?;
    let swap = || {
        let target = std::fs::canonicalize(path)?;
        let mut name = target.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}.tmp", std::process::id()));
        let temp = target.with_file_name(name);
        let done = std::fs::OpenOptions::new()
            .write(true)
            .open(&target) // A read-only file stays as it is.
            .and_then(|f| f.metadata())
            .and_then(|meta| {
                std::fs::write(&temp, bytes)?;
                std::fs::set_permissions(&temp, meta.permissions())?;
                std::fs::rename(&temp, &target)
            });
        if done.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        done
    };
    swap().map_err(|source| Error::Io {
        context: format!("writing {}", path.display()),
        source,
    })
}

/// Read a whole file as bytes; I/O errors carry `reading <path>` as context.
pub(crate) fn read_bytes(session: &Session, path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let path = path.as_ref();
    check(session, FileOp::Read, path)?;
    std::fs::read(path).map_err(|e| Error::Io {
        context: format!("reading {}", path.display()),
        source: e,
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use stubhead_core::{Dataset, FileAccess, Session};

    /// Strings that mean "this code opens a file itself".
    const DIRECT_IO: &[&str] = &[
        "std::fs",
        "File::open",
        "File::create",
        "OpenOptions",
        "use stubhead_sav",
        "stubhead_sav::read_path",
        "stubhead_sav::write_path",
        "stubhead_sav::write_por_path",
    ];

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn only_fsio_touches_the_filesystem() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        assert!(
            files.len() > 5,
            "expected the crate's sources under {}",
            src.display()
        );
        for file in files {
            if file.file_name().is_some_and(|n| n == "fsio.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).expect("read source");
            for needle in DIRECT_IO {
                assert!(
                    !text.contains(needle),
                    "{} uses `{needle}`; route file access through crate::fsio so FileAccess is enforced",
                    file.display()
                );
            }
        }
    }

    #[test]
    fn denied_policy_refuses_reads_and_writes() {
        let mut session = Session::new(Dataset::default());
        session.file_access = FileAccess::denied("no files here");
        let err = super::read_bytes(&session, "/etc/hostname").unwrap_err();
        assert!(
            err.to_string()
                .contains("cannot read /etc/hostname: no files here"),
            "{err}"
        );
        let dir = std::env::temp_dir().join(format!("stubhead-fsio-{}", std::process::id()));
        let target = dir.join("never.sav");
        let err = super::write_sav(&session, &target, &Dataset::default()).unwrap_err();
        assert!(err.to_string().contains("cannot write"), "{err}");
        assert!(!target.exists());
    }

    #[test]
    fn denied_policy_still_reads_the_listed_dataset() {
        let dir = std::env::temp_dir().join(format!("stubhead-fsio-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("data.txt");
        std::fs::write(&file, "1 2\n").unwrap();
        let mut session = Session::new(Dataset::default());
        session.file_access = FileAccess::Denied {
            reason: "only the dataset".into(),
            readable: vec![std::fs::canonicalize(&file).unwrap()],
        };
        assert_eq!(super::read_bytes(&session, &file).unwrap(), b"1 2\n");
        let other = dir.join("other.txt");
        std::fs::write(&other, "x").unwrap();
        assert!(super::read_bytes(&session, &other).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
