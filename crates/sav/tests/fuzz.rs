//! Fuzz-style robustness tests: arbitrary inputs must produce errors, never
//! panics, hangs or out-of-bounds reads.

use std::path::{Path, PathBuf};

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

#[test]
fn arbitrary_files_and_truncations_do_not_panic() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench/tools/pspp/tests/data");
    let mut files = Vec::new();
    collect_files(&dir, &mut files);
    if files.len() <= 10 {
        // The PSPP corpus is gitignored; fall back to the committed demo file so
        // CI still exercises truncations and mutations.
        let demo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../site/demo/demo.sav");
        if demo.exists() {
            files.push(demo);
        } else {
            eprintln!("skipping: no SAV fixtures under {}", dir.display());
            return;
        }
    }

    let mut seed = 0x9e3779b97f4a7c15u64;
    for path in files {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let _ = stubhead_sav::read_bytes(&data);

        let lengths = [
            0,
            1,
            3,
            4,
            7,
            8,
            63,
            64,
            175,
            176,
            177,
            200,
            data.len() / 2,
            data.len().saturating_sub(1),
        ];
        for len in lengths {
            let len = len.min(data.len());
            let _ = stubhead_sav::read_bytes(&data[..len]);
        }

        for _ in 0..8 {
            if data.is_empty() {
                break;
            }
            let mut mutated = data.clone();
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let offset = (seed as usize) % mutated.len();
            mutated[offset] ^= (seed >> 32) as u8 | 1;
            let _ = stubhead_sav::read_bytes(&mutated);
        }
    }
}

#[test]
fn corrupt_headers_are_rejected() {
    for magic in [b"$FL2", b"$FL3"] {
        let mut data = vec![0u8; 176];
        data[..4].copy_from_slice(magic);
        // Layout code 2 (little endian) but nonsense everywhere else.
        data[64..68].copy_from_slice(&2i32.to_le_bytes());
        assert!(stubhead_sav::read_bytes(&data).is_err());
        // Truncated files must not panic either.
        for len in 0..176 {
            let _ = stubhead_sav::read_bytes(&data[..len]);
        }
    }
}
