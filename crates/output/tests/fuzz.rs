//! Deterministic mutation fuzzing of the SPV archive reader, light-table
//! binary parser, and XML parser. Must return clean errors and never panic.

use stubhead_core::{Cell, Chart, ChartKind, ChartSeries, Table};
use stubhead_output::{DocItem, Document, read_spv, write_spv};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn usize(&mut self, max: usize) -> usize {
        (self.next() as usize) % max.max(1)
    }
}

#[test]
fn hostile_and_mutated_spv_archives_never_panic() {
    let mut table = Table::new("Fuzz Table", vec!["A".into(), "B".into()]);
    table.push_row(vec![Cell::Text("row1".into()), Cell::Num(1.25, 2)]);
    let chart = Chart::new(ChartKind::Boxplot, "Box", "G", "Y").with_series(ChartSeries {
        name: "A".into(),
        categories: vec![],
        x: vec![10.0],
        y: vec![1.0, 2.0, 3.0, 4.0, 5.0],
    });
    let doc = Document::new()
        .with(DocItem::heading(1, "Section"))
        .with(DocItem::Table(table))
        .with(DocItem::Chart(chart));
    let valid = write_spv(&doc).expect("write valid spv");

    let mut rng = Rng(0x5076_cafe_babe_0002);

    // 1. Truncations at every 1% step.
    for i in 0..=100 {
        let len = (valid.len() * i) / 100;
        let _ = read_spv(&valid[..len]);
    }

    // 2. Random byte flips in valid SPV archives.
    for _ in 0..300 {
        let mut buf = valid.clone();
        let flips = 1 + rng.usize(6);
        for _ in 0..flips {
            let pos = rng.usize(buf.len());
            buf[pos] ^= (rng.next() & 0xff) as u8 | 1;
        }
        let _ = read_spv(&buf);
    }

    // 3. Random arbitrary byte buffers.
    for _ in 0..300 {
        let len = rng.usize(2048);
        let buf: Vec<u8> = (0..len).map(|_| (rng.next() & 0xff) as u8).collect();
        let _ = read_spv(&buf);
    }
}
