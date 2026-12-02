//! Fuzz-style robustness tests: arbitrary, mutated, truncated, and adversarial
//! `.sav`, `.zsav`, and `.por` inputs must produce clean errors or datasets —
//! never panics, hangs, OOMs, or out-of-bounds reads.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use stubhead_core::{
    Column, ColumnValues, Dataset, Dictionary, MissingRules, Value, ValueLabelSet, VarType,
    Variable,
};
use stubhead_sav::Compression;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed)
    }
    fn next(&mut self) -> u64 {
        // SplitMix64 step for fast, high-quality deterministic pseudo-randomness.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() as usize) % bound
        }
    }
    fn u8(&mut self) -> u8 {
        self.next() as u8
    }
}

const HOSTILE_I32S: [i32; 12] = [
    0,
    1,
    -1,
    -2,
    -3,
    252,
    255,
    256,
    0x00ff_ffff,
    0x7fff_ffff,
    i32::MIN,
    -0x0100_0000,
];

fn mutate_buffer(seed_data: &[u8], rng: &mut Rng) -> Vec<u8> {
    if seed_data.is_empty() {
        return Vec::new();
    }
    let mut buf = seed_data.to_vec();
    match rng.usize(7) {
        0 => {
            // Single or few bit flips.
            let flips = 1 + rng.usize(4);
            for _ in 0..flips {
                let off = rng.usize(buf.len());
                buf[off] ^= 1u8 << rng.usize(8);
            }
        }
        1 => {
            // Byte overwrites at random positions.
            let count = 1 + rng.usize(6);
            for _ in 0..count {
                let off = rng.usize(buf.len());
                buf[off] = rng.u8();
            }
        }
        2 => {
            // Truncate to a random length.
            let new_len = rng.usize(buf.len());
            buf.truncate(new_len);
        }
        3 => {
            // Splice a hostile 32-bit integer (little or big endian).
            if buf.len() >= 4 {
                let off = rng.usize(buf.len() - 3);
                let val = HOSTILE_I32S[rng.usize(HOSTILE_I32S.len())];
                let bytes = if rng.next() & 1 == 0 {
                    val.to_le_bytes()
                } else {
                    val.to_be_bytes()
                };
                buf[off..off + 4].copy_from_slice(&bytes);
            }
        }
        4 => {
            // Splice a hostile 64-bit integer.
            if buf.len() >= 8 {
                let off = rng.usize(buf.len() - 7);
                let val = match rng.usize(6) {
                    0 => 0i64,
                    1 => -1i64,
                    2 => i64::MAX,
                    3 => i64::MIN,
                    4 => 1i64 << 40,
                    _ => rng.next() as i64,
                };
                buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
            }
        }
        5 => {
            // Delete a random slice.
            if buf.len() > 8 {
                let start = rng.usize(buf.len() - 1);
                let del = (1 + rng.usize(32)).min(buf.len() - start);
                buf.drain(start..start + del);
            }
        }
        _ => {
            // Insert random bytes (capped to keep fuzz inputs compact).
            if buf.len() < 16_384 {
                let start = rng.usize(buf.len() + 1);
                let ins = 1 + rng.usize(24);
                let extra: Vec<u8> = (0..ins).map(|_| rng.u8()).collect();
                buf.splice(start..start, extra);
            }
        }
    }
    buf
}

fn rich_seed_dataset() -> Dataset {
    let mut ds = Dataset::default();
    let mut num = Variable::new("LongNumericVariable_01", VarType::Numeric);
    num.label = "Numeric variable with missing range".into();
    num.missing = MissingRules::RangePlus {
        lo: f64::NEG_INFINITY,
        hi: -1.0,
        discrete: 99.0,
    };
    num.value_labels = Some(ValueLabelSet {
        labels: vec![
            (Value::Num(1.0), "One".into()),
            (Value::Num(2.0), "Two".into()),
        ],
    });

    let mut short_s = Variable::new("ShortStr", VarType::String(8));
    short_s.missing = MissingRules::Strings(vec!["NA".into(), "DK".into()]);
    short_s.value_labels = Some(ValueLabelSet {
        labels: vec![(Value::Str("ok".into()), "Okay".into())],
    });

    let mut long_s = Variable::new("LongStr24", VarType::String(24));
    long_s.missing = MissingRules::Strings(vec!["MISSING".into()]);
    long_s.value_labels = Some(ValueLabelSet {
        labels: vec![(Value::Str("choice_one".into()), "Choice 1".into())],
    });

    let mut vls = Variable::new("VeryLongStringVar", VarType::String(600));
    vls.missing = MissingRules::Strings(vec!["MISS".into()]);

    ds.dict = Dictionary {
        vars: vec![num, short_s, long_s, vls],
        n_cases: 3,
        weight: Some(0),
        encoding: "UTF-8".into(),
        file_label: "Fuzz seed label".into(),
        documents: vec!["Seed document line 1".into(), "Seed document line 2".into()],
        ..Default::default()
    };
    ds.columns = vec![
        Column {
            values: ColumnValues::Num(vec![1.0, f64::NAN, 99.0]),
        },
        Column {
            values: ColumnValues::Str(vec![Some("ok".into()), Some("NA".into()), None]),
        },
        Column {
            values: ColumnValues::Str(vec![
                Some("choice_one".into()),
                Some("MISSING".into()),
                Some("".into()),
            ]),
        },
        Column {
            values: ColumnValues::Str(vec![
                Some("x".repeat(600)),
                Some("MISS".into()),
                Some("short".into()),
            ]),
        },
    ];
    ds
}

fn empty_seed_dataset() -> Dataset {
    let mut ds = Dataset::default();
    ds.dict.vars.push(Variable::new("X", VarType::Numeric));
    ds.dict.vars.push(Variable::new("S", VarType::String(12)));
    ds.dict.encoding = "UTF-8".into();
    ds.columns = vec![
        Column {
            values: ColumnValues::Num(Vec::new()),
        },
        Column {
            values: ColumnValues::Str(Vec::new()),
        },
    ];
    ds
}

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
        let demo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../site/demo/demo.sav");
        if demo.exists() {
            files.push(demo);
        } else {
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
        for len in 0..176 {
            let _ = stubhead_sav::read_bytes(&data[..len]);
        }
    }
}

#[test]
fn fuzz_sav_mutations_no_panic() {
    let start = Instant::now();
    let rich = rich_seed_dataset();
    let empty = empty_seed_dataset();
    let seeds = [
        stubhead_sav::write_bytes_with(&rich, Compression::None).unwrap(),
        stubhead_sav::write_bytes_with(&rich, Compression::Bytecode).unwrap(),
        stubhead_sav::write_bytes_with(&empty, Compression::None).unwrap(),
        stubhead_sav::write_bytes_with(&empty, Compression::Bytecode).unwrap(),
    ];

    let mut rng = Rng::new(0x5a71_0001);
    let iterations = 800;
    for i in 0..iterations {
        let base = &seeds[i % seeds.len()];
        let mutated = mutate_buffer(base, &mut rng);
        let _ = stubhead_sav::read_bytes(&mutated);
    }

    // Targeted header corruption: unknown ncases + 0 variables + bogus record types.
    for ncases in [-1i32, 0, 1, 1_000_000, i32::MAX] {
        let mut h = vec![0u8; 184];
        h[..4].copy_from_slice(b"$FL2");
        h[64..68].copy_from_slice(&2i32.to_le_bytes());
        h[80..84].copy_from_slice(&ncases.to_le_bytes());
        h[84..92].copy_from_slice(&100.0f64.to_le_bytes());
        h[176..180].copy_from_slice(&999i32.to_le_bytes());
        let _ = stubhead_sav::read_bytes(&h);
    }

    assert!(
        start.elapsed().as_secs_f64() < 2.0,
        "sav fuzz exceeded budget: {:?}",
        start.elapsed()
    );
}

#[test]
fn fuzz_zsav_mutations_and_zip_bombs() {
    let start = Instant::now();
    let rich = rich_seed_dataset();
    let empty = empty_seed_dataset();
    let zsav_rich = stubhead_sav::write_bytes_with(&rich, Compression::Zlib).unwrap();
    let zsav_empty = stubhead_sav::write_bytes_with(&empty, Compression::Zlib).unwrap();
    let seeds = [zsav_rich.as_slice(), zsav_empty.as_slice()];

    let mut rng = Rng::new(0x25a7_0002);
    let iterations = 800;
    for i in 0..iterations {
        let base = seeds[i % seeds.len()];
        let mutated = mutate_buffer(base, &mut rng);
        let _ = stubhead_sav::read_bytes(&mutated);
    }

    // Explicit zip-bomb tests against $FL3 zlib section.
    let rec999 = [999i32.to_le_bytes(), 0i32.to_le_bytes()].concat();
    let zstart = zsav_empty
        .windows(8)
        .position(|w| w == rec999)
        .expect("record 999")
        + 8;

    // 1) A real zlib stream that inflates to 2 MiB of zeros while claiming only 64 bytes.
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    enc.write_all(&vec![0u8; 2 * 1024 * 1024]).unwrap();
    let compressed_bomb = enc.finish().unwrap();

    for (claimed_uncomp, claimed_n_blocks) in [
        (64i32, 1i32),
        (2 * 1024 * 1024 - 1, 1i32),
        (i32::MAX, 1i32),
        (-1i32, 1i32),
        (0x0100_0000i32, 1i32),
        (1024, i32::MAX),
    ] {
        let mut bomb = zsav_empty[..zstart].to_vec();
        let comp_ofs = zstart + 24;
        let trailer_ofs = comp_ofs + compressed_bomb.len();
        let trailer_len = 48usize;
        bomb.extend_from_slice(&(zstart as i64).to_le_bytes());
        bomb.extend_from_slice(&(trailer_ofs as i64).to_le_bytes());
        bomb.extend_from_slice(&(trailer_len as i64).to_le_bytes());
        bomb.extend_from_slice(&compressed_bomb);
        bomb.extend_from_slice(&(-100i64).to_le_bytes());
        bomb.extend_from_slice(&0i64.to_le_bytes());
        bomb.extend_from_slice(&0x3ff000i32.to_le_bytes());
        bomb.extend_from_slice(&claimed_n_blocks.to_le_bytes());
        bomb.extend_from_slice(&(zstart as i64).to_le_bytes());
        bomb.extend_from_slice(&(comp_ofs as i64).to_le_bytes());
        bomb.extend_from_slice(&claimed_uncomp.to_le_bytes());
        bomb.extend_from_slice(&(compressed_bomb.len() as i32).to_le_bytes());
        assert!(
            stubhead_sav::read_bytes(&bomb).is_err(),
            "zip bomb (claimed_uncomp={claimed_uncomp}, n_blocks={claimed_n_blocks}) must fail"
        );
    }

    // 1b) Multi-block bomb whose distinct compressed chunks exceed max_decompressed for ncases=0.
    {
        let mut big_bomb = zsav_empty[..zstart].to_vec();
        let n_blocks = 5usize; // 5 * 2 MiB = 10 MiB > 2 * ZBLOCK_SIZE (~8 MiB)
        let mut offsets = Vec::new();
        big_bomb.extend_from_slice(&[0u8; 24]);
        for _ in 0..n_blocks {
            let ofs = big_bomb.len();
            big_bomb.extend_from_slice(&compressed_bomb);
            offsets.push(ofs);
        }
        let trailer_ofs = big_bomb.len();
        big_bomb.extend_from_slice(&(-100i64).to_le_bytes());
        big_bomb.extend_from_slice(&0i64.to_le_bytes());
        big_bomb.extend_from_slice(&0x3ff000i32.to_le_bytes());
        big_bomb.extend_from_slice(&(n_blocks as i32).to_le_bytes());
        for (i, ofs) in offsets.into_iter().enumerate() {
            big_bomb.extend_from_slice(&((zstart + i * 2 * 1024 * 1024) as i64).to_le_bytes());
            big_bomb.extend_from_slice(&(ofs as i64).to_le_bytes());
            big_bomb.extend_from_slice(&(2 * 1024 * 1024i32).to_le_bytes());
            big_bomb.extend_from_slice(&(compressed_bomb.len() as i32).to_le_bytes());
        }
        let trailer_len = big_bomb.len() - trailer_ofs;
        big_bomb[zstart..zstart + 8].copy_from_slice(&(zstart as i64).to_le_bytes());
        big_bomb[zstart + 8..zstart + 16].copy_from_slice(&(trailer_ofs as i64).to_le_bytes());
        big_bomb[zstart + 16..zstart + 24].copy_from_slice(&(trailer_len as i64).to_le_bytes());
        assert!(
            stubhead_sav::read_bytes(&big_bomb).is_err(),
            "oversized multi-block zip bomb must be rejected"
        );
    }

    // 2) Block-aliasing bomb: 128 descriptors reusing the same 2 MiB-inflating chunk.
    let mut alias_bomb = zsav_empty[..zstart].to_vec();
    let comp_ofs = zstart + 24;
    let trailer_ofs = comp_ofs + compressed_bomb.len();
    let n_blocks = 128usize;
    let trailer_len = 24 + n_blocks * 24;
    alias_bomb.extend_from_slice(&(zstart as i64).to_le_bytes());
    alias_bomb.extend_from_slice(&(trailer_ofs as i64).to_le_bytes());
    alias_bomb.extend_from_slice(&(trailer_len as i64).to_le_bytes());
    alias_bomb.extend_from_slice(&compressed_bomb);
    alias_bomb.extend_from_slice(&(-100i64).to_le_bytes());
    alias_bomb.extend_from_slice(&0i64.to_le_bytes());
    alias_bomb.extend_from_slice(&0x3ff000i32.to_le_bytes());
    alias_bomb.extend_from_slice(&(n_blocks as i32).to_le_bytes());
    for i in 0..n_blocks {
        alias_bomb.extend_from_slice(&((zstart + i * 2 * 1024 * 1024) as i64).to_le_bytes());
        alias_bomb.extend_from_slice(&(comp_ofs as i64).to_le_bytes());
        alias_bomb.extend_from_slice(&(2 * 1024 * 1024i32).to_le_bytes());
        alias_bomb.extend_from_slice(&(compressed_bomb.len() as i32).to_le_bytes());
    }
    assert!(
        stubhead_sav::read_bytes(&alias_bomb).is_err(),
        "aliasing zip bomb must be rejected"
    );

    assert!(
        start.elapsed().as_secs_f64() < 2.0,
        "zsav fuzz exceeded budget: {:?}",
        start.elapsed()
    );
}

#[test]
fn fuzz_por_mutations_and_adversarial_inputs() {
    let start = Instant::now();
    let rich = rich_seed_dataset();
    let empty = empty_seed_dataset();
    let por_rich = stubhead_sav::write_por(&rich).unwrap();
    let por_empty = stubhead_sav::write_por(&empty).unwrap();
    let seeds = [por_rich.as_slice(), por_empty.as_slice()];

    let mut rng = Rng::new(0x0000_9043);
    let iterations = 800;
    for i in 0..iterations {
        let base = seeds[i % seeds.len()];
        let mutated = mutate_buffer(base, &mut rng);
        let _ = stubhead_sav::read_bytes(&mutated);
    }

    // Adversarial portable inputs:
    let por_hdr_end = por_empty
        .windows(8)
        .position(|w| w == b"SPSSPORT")
        .expect("SPSSPORT marker")
        + 8;

    // 1) 0 variables followed by non-Z data bytes (must not infinite loop).
    let mut por_zero_vars = por_empty[..por_hdr_end].to_vec();
    por_zero_vars.extend_from_slice(b"A8/202612026/12000040/51/F1/2/3/4/5/");
    let ds = stubhead_sav::read_bytes(&por_zero_vars).expect("0-var por must not hang");
    assert_eq!(ds.n_cases(), 0);

    // 2) Huge base-30 string length and extreme exponents.
    for payload in [
        b"A8/202612026/12000041/51/70/1/X5/8/2/5/8/2/F1+TTTTTT/".as_slice(),
        b"A8/202612026/12000041/51/70/1/X5/8/2/5/8/2/F1-TTTTTT/".as_slice(),
        b"A8/202612026/12000041/51/71/1/S1/1/0/1/1/0/FTTTTTT/abc".as_slice(),
        b"A8/202612026/12000041/51/70/1/X5/8/2/5/8/2/F+++---.../".as_slice(),
    ] {
        let mut p = por_empty[..por_hdr_end].to_vec();
        p.extend_from_slice(payload);
        let _ = stubhead_sav::read_bytes(&p);
    }

    assert!(
        start.elapsed().as_secs_f64() < 2.0,
        "por fuzz exceeded budget: {:?}",
        start.elapsed()
    );
}
