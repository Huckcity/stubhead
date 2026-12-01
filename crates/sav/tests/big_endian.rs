//! Big-endian system files must read exactly like little-endian ones.

use stubhead_core::VarType;

fn be_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn be_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn be_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_be_bytes());
}

#[test]
fn big_endian_uncompressed_file() {
    let mut data = Vec::new();
    data.extend_from_slice(b"$FL2");
    // Product name.
    data.extend(std::iter::repeat_n(b' ', 60));
    be_i32(&mut data, 2); // layout
    be_i32(&mut data, 1); // octs per case
    be_i32(&mut data, 0); // compression
    be_i32(&mut data, 0); // weight
    be_i32(&mut data, 3); // cases
    be_f64(&mut data, 100.0); // bias
    data.extend_from_slice(b"01 Jan 00");
    data.extend_from_slice(b"00:00:00");
    data.extend(std::iter::repeat_n(b' ', 64));
    data.extend_from_slice(&[0, 0, 0]);

    // One numeric variable.
    be_i32(&mut data, 2);
    be_i32(&mut data, 0); // numeric
    be_i32(&mut data, 0); // no label
    be_i32(&mut data, 0); // no missing
    be_u32(&mut data, (5 << 16) | (8 << 8) | 2); // F8.2
    be_u32(&mut data, (5 << 16) | (8 << 8) | 2);
    data.extend_from_slice(b"X       ");
    be_i32(&mut data, 999);
    be_i32(&mut data, 0);

    // Cases: 1.5, system-missing (SPSS's -DBL_MAX sentinel), 2.5.
    be_f64(&mut data, 1.5);
    be_f64(&mut data, -f64::MAX);
    be_f64(&mut data, 2.5);

    let ds = stubhead_sav::read_bytes(&data).expect("big-endian file must read");
    assert_eq!(ds.n_cases(), 3);
    assert_eq!(ds.dict.vars.len(), 1);
    assert_eq!(ds.dict.vars[0].name, "X");
    assert!(matches!(ds.dict.vars[0].var_type, VarType::Numeric));
    let values = ds.num_column(0).unwrap();
    assert_eq!(values[0], 1.5);
    assert!(
        values[1].is_nan(),
        "system-missing sentinel must become NaN"
    );
    assert_eq!(values[2], 2.5);
}

#[test]
fn big_endian_bytecode_file() {
    let mut data = Vec::new();
    data.extend_from_slice(b"$FL2");
    data.extend(std::iter::repeat_n(b' ', 60));
    be_i32(&mut data, 2);
    be_i32(&mut data, 1);
    be_i32(&mut data, 1); // bytecode
    be_i32(&mut data, 0);
    be_i32(&mut data, 2);
    be_f64(&mut data, 100.0);
    data.extend_from_slice(b"01 Jan 00");
    data.extend_from_slice(b"00:00:00");
    data.extend(std::iter::repeat_n(b' ', 64));
    data.extend_from_slice(&[0, 0, 0]);

    be_i32(&mut data, 2);
    be_i32(&mut data, 0);
    be_i32(&mut data, 0);
    be_i32(&mut data, 0);
    be_u32(&mut data, (5 << 16) | (8 << 8) | 2);
    be_u32(&mut data, (5 << 16) | (8 << 8) | 2);
    data.extend_from_slice(b"X       ");
    be_i32(&mut data, 999);
    be_i32(&mut data, 0);

    // Opcodes: literal 1.5 (big-endian literal), then 255 (missing), then 252.
    data.extend_from_slice(&[253, 255, 252, 0, 0, 0, 0, 0]);
    be_f64(&mut data, 1.5);

    let ds = stubhead_sav::read_bytes(&data).expect("big-endian bytecode must read");
    assert_eq!(ds.n_cases(), 2);
    let values = ds.num_column(0).unwrap();
    assert_eq!(values[0], 1.5);
    assert!(values[1].is_nan());
}
