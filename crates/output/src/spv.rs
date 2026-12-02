//! Reading and writing SPSS Viewer (`.spv`) files.
//!
//! A `.spv` file is a Zip archive of `outputViewerNNNNNNNNNN.xml` structure
//! members plus `*_lightTableData.bin` detail members, with
//! `META-INF/MANIFEST.MF` last.  This module writes that layout for a
//! [`Document`] and reads it back, mapping pivot tables onto the core table IR
//! as far as the IR can represent them.

use std::path::Path;

use stubhead_core::{Chart, ChartKind, ChartSeries, Error, Result, Table};

use crate::charts::{chart_kind_str, chart_to_svg};
use crate::doc::{DocItem, Document};
use crate::light;
use crate::xml::{XmlNode, escape_attr, escape_text, html_to_text, parse_xml};
use crate::zip::{ZipArchive, ZipWriter};

const MANIFEST: &str = "META-INF/MANIFEST.MF";
const STRUCTURE_NS: &str = "http://xml.spss.com/spss/viewer/viewer-tree";
const PAGESETUP_NS: &str = "http://xml.spss.com/spss/viewer/viewer-pagesetup";
const TEXT_NS: &str = "http://xml.spss.com/spss/viewer/viewer-text";
const TABLE_NS: &str = "http://xml.spss.com/spss/viewer/viewer-table";

/// Encodes a document as an SPV file.
pub fn write_spv(doc: &Document) -> Result<Vec<u8>> {
    let root = build_tree(doc)?;
    let mut write = SpvWriter {
        zip: ZipWriter::new(Vec::new()),
        table_id: 0,
        chart_id: 0,
        member: 0,
        first_member: true,
        pending_break: false,
        pending_details: Vec::new(),
    };

    for block in &root {
        match block {
            Block::Heading { .. } => {
                let body = write.heading_xml(block)?;
                let name = format!("outputViewer{:010}_heading.xml", write.member);
                write.member += 1;
                let xml = write.wrap_member(&body);
                write.zip.add(&name, xml.as_bytes())?;
                write.flush_details()?;
            }
            Block::PageBreak => write.pending_break = true,
            _ => {
                let Some(body) = write.block_xml(block)? else {
                    continue;
                };
                let name = format!("outputViewer{:010}.xml", write.member);
                write.member += 1;
                let xml = write.wrap_member(&body);
                write.zip.add(&name, xml.as_bytes())?;
                write.flush_details()?;
            }
        }
    }

    if write.member == 0 {
        // An empty document still needs one well-formed structure member.
        let body = write.container_text("Log", "No output")?;
        let xml = write.wrap_member(&body);
        write
            .zip
            .add("outputViewer0000000000.xml", xml.as_bytes())?;
        write.flush_details()?;
    }

    write.zip.add(MANIFEST, b"allowPivoting=true")?;
    write.zip.finish()
}

/// Writes a document to `path`.
pub fn write_spv_file(path: impl AsRef<Path>, doc: &Document) -> Result<()> {
    let bytes = write_spv(doc)?;
    std::fs::write(path, bytes).map_err(|e| Error::other(format!("spv: write failed: {e}")))
}

struct SpvWriter {
    zip: ZipWriter<Vec<u8>>,
    table_id: u32,
    chart_id: u32,
    member: u32,
    first_member: bool,
    pending_break: bool,
    pending_details: Vec<(String, Vec<u8>)>,
}

impl SpvWriter {
    fn wrap_member(&mut self, body: &str) -> String {
        let mut xml = String::with_capacity(body.len() + 1024);
        xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        xml.push_str(&format!(
            "<heading creator=\"stubhead\" creator-version=\"21\" xmlns=\"{}\" xmlns:vps=\"{}\" xmlns:vtx=\"{}\" xmlns:vtb=\"{}\">",
            STRUCTURE_NS, PAGESETUP_NS, TEXT_NS, TABLE_NS
        ));
        xml.push_str("<label>Output</label>");
        if self.first_member {
            xml.push_str("<vps:pageSetup initial-page-number=\"1\" chart-size=\"as-is\" margin-left=\"0.25in\" margin-right=\"0.25in\" margin-top=\"0.25in\" margin-bottom=\"0.25in\" paper-height=\"11.00in\" paper-width=\"8.50in\" reference-orientation=\"0deg\" space-after=\"12.0pt\"><vps:pageHeader/><vps:pageFooter/></vps:pageSetup>");
            self.first_member = false;
        }
        xml.push_str(body);
        xml.push_str("</heading>");
        xml
    }

    fn heading_xml(&mut self, block: &Block) -> Result<String> {
        let Block::Heading {
            label,
            command,
            children,
        } = block
        else {
            return Err(Error::other("spv: internal heading error"));
        };
        let mut xml = String::new();
        xml.push_str("<heading");
        if let Some(command) = command {
            xml.push_str(&format!(" commandName=\"{}\"", escape_attr(command)));
        }
        xml.push_str("><label>");
        xml.push_str(&escape_text(label));
        xml.push_str("</label>");
        for child in children {
            if let Some(fragment) = self.block_xml(child)? {
                xml.push_str(&fragment);
            }
        }
        xml.push_str("</heading>");
        Ok(xml)
    }

    fn block_xml(&mut self, block: &Block) -> Result<Option<String>> {
        match block {
            Block::Heading { .. } => Ok(Some(self.heading_xml(block)?)),
            Block::Text(text) => Ok(Some(self.container_text("Log", text)?)),
            Block::Table(table) => Ok(Some(self.container_table(table)?)),
            Block::Chart(chart) => Ok(Some(self.container_chart(chart)?)),
            Block::PageBreak => {
                self.pending_break = true;
                Ok(None)
            }
        }
    }

    fn container_open(&mut self, label: &str) -> String {
        let mut xml = String::from("<container visibility=\"visible\"");
        if self.pending_break {
            xml.push_str(" page-break-before=\"always\"");
            self.pending_break = false;
        }
        xml.push('>');
        xml.push_str("<label>");
        xml.push_str(&escape_text(label));
        xml.push_str("</label>");
        xml
    }

    fn flush_details(&mut self) -> Result<()> {
        for (name, bytes) in self.pending_details.drain(..) {
            self.zip.add(&name, &bytes)?;
        }
        Ok(())
    }

    fn container_text(&mut self, label: &str, text: &str) -> Result<String> {
        let mut xml = self.container_open(label);
        xml.push_str("<text commandName=\"log\" type=\"log\"><html lang=\"en\">");
        xml.push_str(&escape_text(text));
        xml.push_str("</html></text></container>");
        Ok(xml)
    }

    fn container_table(&mut self, table: &Table) -> Result<String> {
        self.table_id += 1;
        let id = self.table_id;
        let member = format!("{id:010}_lightTableData.bin");
        let title = if table.title.is_empty() {
            "Table".to_string()
        } else {
            table.title.clone()
        };
        let mut encoded = table.clone();
        if encoded.title.is_empty() {
            encoded.title = title.clone();
        }
        let bytes = light::encode(&encoded, id as u64)?;
        self.pending_details.push((member.clone(), bytes));

        let mut xml = self.container_open(&title);
        xml.push_str("<table commandName=\"Stubhead\" type=\"table\" subType=\"");
        xml.push_str(&escape_attr(&title));
        xml.push_str("\" tableId=\"");
        xml.push_str(&id.to_string());
        xml.push_str("\"><tableStructure><dataPath>");
        xml.push_str(&escape_text(&member));
        xml.push_str("</dataPath></tableStructure></table></container>");
        Ok(xml)
    }

    fn container_chart(&mut self, chart: &Chart) -> Result<String> {
        self.chart_id += 1;
        let id = self.chart_id;
        let member = format!("{id:010}_chart.xml");
        let label = if chart.title.is_empty() {
            "Chart"
        } else {
            &chart.title
        };
        let chart_xml = encode_chart_xml(chart);
        self.pending_details
            .push((member.clone(), chart_xml.into_bytes()));

        let mut xml = self.container_open(label);
        xml.push_str(&format!(
            "<graph commandName=\"Stubhead\" VDPId=\"{id:010}\"><path>"
        ));
        xml.push_str(&escape_text(&member));
        xml.push_str("</path></graph></container>");
        Ok(xml)
    }
}

fn encode_chart_xml(chart: &Chart) -> String {
    let mut xml = String::with_capacity(2048);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(&format!(
        "<chart format=\"stubhead-chart-v1\" kind=\"{}\">",
        chart_kind_str(&chart.kind)
    ));
    xml.push_str("<title>");
    xml.push_str(&escape_text(&chart.title));
    xml.push_str("</title>");
    if let Some(sub) = &chart.subtitle {
        xml.push_str("<subtitle>");
        xml.push_str(&escape_text(sub));
        xml.push_str("</subtitle>");
    }
    xml.push_str("<xLabel>");
    xml.push_str(&escape_text(&chart.x_label));
    xml.push_str("</xLabel><yLabel>");
    xml.push_str(&escape_text(&chart.y_label));
    xml.push_str("</yLabel><seriesList>");
    for s in &chart.series {
        xml.push_str(&format!("<series name=\"{}\">", escape_attr(&s.name)));
        xml.push_str("<categories>");
        for cat in &s.categories {
            xml.push_str("<cat>");
            xml.push_str(&escape_text(cat));
            xml.push_str("</cat>");
        }
        xml.push_str("</categories><x>");
        for &v in &s.x {
            xml.push_str("<v>");
            xml.push_str(&encode_f64(v));
            xml.push_str("</v>");
        }
        xml.push_str("</x><y>");
        for &v in &s.y {
            xml.push_str("<v>");
            xml.push_str(&encode_f64(v));
            xml.push_str("</v>");
        }
        xml.push_str("</y></series>");
    }
    xml.push_str("</seriesList><svgPayload>");
    xml.push_str(&chart_to_svg(chart));
    xml.push_str("</svgPayload></chart>");
    xml
}

fn encode_f64(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v.is_infinite() {
        if v.is_sign_positive() {
            "inf".to_string()
        } else {
            "-inf".to_string()
        }
    } else {
        format!("{v}")
    }
}

fn decode_f64(s: &str) -> Result<f64> {
    let trimmed = s.trim();
    match trimmed {
        "NaN" | "nan" => Ok(f64::NAN),
        "inf" | "Infinity" | "+inf" => Ok(f64::INFINITY),
        "-inf" | "-Infinity" => Ok(f64::NEG_INFINITY),
        other => other
            .parse::<f64>()
            .map_err(|_| Error::format(0, format!("spv: invalid chart number {other:?}"))),
    }
}

enum Block {
    Heading {
        label: String,
        command: Option<String>,
        children: Vec<Block>,
    },
    Text(String),
    Table(Table),
    Chart(Chart),
    PageBreak,
}

fn build_tree(doc: &Document) -> Result<Vec<Block>> {
    let mut root: Vec<Block> = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    for item in &doc.items {
        match item {
            DocItem::Heading(heading) => {
                let level = heading.level.max(1) as usize;
                if level > path.len() + 1 {
                    return Err(Error::other(format!(
                        "spv: heading {:?} jumps from level {} to {}",
                        heading.label,
                        path.len(),
                        level
                    )));
                }
                path.truncate(level - 1);
                let children = children_at_mut(&mut root, &path);
                children.push(Block::Heading {
                    label: heading.label.clone(),
                    command: heading.command.clone(),
                    children: Vec::new(),
                });
                let index = children.len() - 1;
                path.push(index);
            }
            DocItem::Text(text) => {
                children_at_mut(&mut root, &path).push(Block::Text(text.clone()));
            }
            DocItem::Table(table) => {
                children_at_mut(&mut root, &path).push(Block::Table(table.clone()));
            }
            DocItem::Chart(chart) => {
                children_at_mut(&mut root, &path).push(Block::Chart(chart.clone()));
            }
            DocItem::PageBreak => {
                children_at_mut(&mut root, &path).push(Block::PageBreak);
            }
        }
    }
    Ok(root)
}

fn children_at_mut<'a>(root: &'a mut Vec<Block>, path: &[usize]) -> &'a mut Vec<Block> {
    let mut current = root;
    for &index in path {
        match &mut current[index] {
            Block::Heading { children, .. } => current = children,
            _ => unreachable!("heading path points at a non-heading"),
        }
    }
    current
}

// ---------------------------------------------------------------------------
// Reader

/// Decodes an SPV file into a document.
pub fn read_spv(bytes: &[u8]) -> Result<Document> {
    let archive = ZipArchive::read(bytes)?;
    let mut members: Vec<(u32, &str)> = Vec::new();
    for name in archive.names() {
        if let Some((number, _is_heading)) = parse_structure_name(name) {
            members.push((number, name));
        }
    }
    if members.is_empty() {
        return Err(Error::format(0, "spv: no structure members found"));
    }
    members.sort_by_key(|(number, _)| *number);

    let mut doc = Document::new();
    for (_, name) in members {
        let data = archive
            .get(name)
            .ok_or_else(|| Error::format(0, format!("spv: missing member {name}")))?;
        let root = parse_xml(data)?;
        if root.name != "heading" {
            return Err(Error::format(
                0,
                format!("spv: {name} has root element <{}>", root.name),
            ));
        }
        let mut first = true;
        for child in &root.children {
            match child.name.as_str() {
                "label" | "pageSetup" => {}
                _ => {
                    if first {
                        first = false;
                    }
                    walk_structure(child, 0, &archive, &mut doc)?;
                }
            }
        }
    }
    Ok(doc)
}

/// Reads an SPV file from `path`.
pub fn read_spv_file(path: impl AsRef<Path>) -> Result<Document> {
    let bytes = std::fs::read(path).map_err(|e| Error::other(format!("spv: read failed: {e}")))?;
    read_spv(&bytes)
}

fn parse_structure_name(name: &str) -> Option<(u32, bool)> {
    let rest = name.strip_prefix("outputViewer")?.strip_suffix(".xml")?;
    let (number, heading) = match rest.strip_suffix("_heading") {
        Some(number) => (number, true),
        None => (rest, false),
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((number.parse().ok()?, heading))
}

fn walk_structure(
    node: &XmlNode,
    depth: u8,
    archive: &ZipArchive,
    doc: &mut Document,
) -> Result<()> {
    match node.name.as_str() {
        "heading" => {
            let label = node
                .child("label")
                .map(|label| label.deep_text())
                .unwrap_or_default();
            doc.items.push(DocItem::Heading(crate::doc::Heading {
                label,
                command: node.attr("commandName").map(str::to_string),
                level: depth + 1,
            }));
            for child in &node.children {
                match child.name.as_str() {
                    "label" | "pageSetup" => {}
                    _ => walk_structure(child, depth + 1, archive, doc)?,
                }
            }
        }
        "container" => {
            if node.attr("page-break-before") == Some("always") && !doc.items.is_empty() {
                doc.items.push(DocItem::PageBreak);
            }
            for child in &node.children {
                match child.name.as_str() {
                    "label" => {}
                    "table" => {
                        if let Some(table) = read_table(child, archive)? {
                            doc.items.push(DocItem::Table(table));
                        }
                    }
                    "text" => {
                        let content = child
                            .child("html")
                            .map(|html| html_to_text(&html.deep_text()))
                            .unwrap_or_default();
                        doc.items.push(DocItem::Text(content));
                    }
                    "graph" => {
                        if let Some(chart) = read_chart(child, archive)? {
                            doc.items.push(DocItem::Chart(chart));
                        }
                    }
                    // Models, images and trees are not part of the IR;
                    // skipping them keeps import useful.
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn read_table(node: &XmlNode, archive: &ZipArchive) -> Result<Option<Table>> {
    let Some(structure) = node.child("tableStructure") else {
        return Err(Error::format(0, "spv: table has no tableStructure"));
    };
    let legacy = structure.child("path").is_some();
    let data_path = structure
        .child("dataPath")
        .map(|path| path.deep_text().trim().to_string())
        .filter(|path| !path.is_empty());
    if legacy {
        // Legacy tables pair table.xml with tableData.bin; decoding that
        // format is out of scope and the table is skipped.
        return Ok(None);
    }
    let Some(data_path) = data_path else {
        return Err(Error::format(0, "spv: table has no dataPath"));
    };
    let data = archive
        .get(&data_path)
        .ok_or_else(|| Error::format(0, format!("spv: missing table member {data_path}")))?;
    let decoded = light::decode(data)?;
    let mut table = decoded.table;
    if table.title.is_empty()
        && let Some(subtype) = node.attr("subType")
    {
        table.title = subtype.to_string();
    }
    Ok(Some(table))
}

fn read_chart(node: &XmlNode, archive: &ZipArchive) -> Result<Option<Chart>> {
    let Some(path_node) = node.child("path") else {
        return Ok(None);
    };
    let path = path_node.deep_text().trim().to_string();
    if path.is_empty() {
        return Ok(None);
    }
    let data = archive
        .get(&path)
        .ok_or_else(|| Error::format(0, format!("spv: missing chart member {path}")))?;
    let root = parse_xml(data)?;
    if root.name != "chart" || root.attr("format") != Some("stubhead-chart-v1") {
        // Foreign SPSS ViZML graph member; skip gracefully.
        return Ok(None);
    }
    let kind = match root.attr("kind") {
        Some("bar") => ChartKind::Bar,
        Some("line") => ChartKind::Line,
        Some("histogram") => ChartKind::Histogram,
        Some("scatter") => ChartKind::Scatter,
        Some("boxplot") => ChartKind::Boxplot,
        Some("qq_plot") => ChartKind::QqPlot,
        other => {
            return Err(Error::format(
                0,
                format!("spv: unknown chart kind {other:?} in {path}"),
            ));
        }
    };
    let title = root
        .child("title")
        .map(|n| n.text.clone())
        .unwrap_or_default();
    let subtitle = root.child("subtitle").map(|n| n.text.clone());
    let x_label = root
        .child("xLabel")
        .map(|n| n.text.clone())
        .unwrap_or_default();
    let y_label = root
        .child("yLabel")
        .map(|n| n.text.clone())
        .unwrap_or_default();

    let mut series = Vec::new();
    if let Some(series_list) = root.child("seriesList") {
        for s_node in &series_list.children {
            if s_node.name != "series" {
                continue;
            }
            let name = s_node.attr("name").unwrap_or("").to_string();
            let categories = s_node
                .child("categories")
                .map(|cats| {
                    cats.children
                        .iter()
                        .filter(|c| c.name == "cat")
                        .map(|c| c.text.clone())
                        .collect()
                })
                .unwrap_or_default();
            let mut x = Vec::new();
            if let Some(x_node) = s_node.child("x") {
                for v_node in &x_node.children {
                    if v_node.name == "v" {
                        x.push(decode_f64(&v_node.text)?);
                    }
                }
            }
            let mut y = Vec::new();
            if let Some(y_node) = s_node.child("y") {
                for v_node in &y_node.children {
                    if v_node.name == "v" {
                        y.push(decode_f64(&v_node.text)?);
                    }
                }
            }
            series.push(ChartSeries {
                name,
                categories,
                x,
                y,
            });
        }
    }

    Ok(Some(Chart {
        kind,
        title,
        subtitle,
        x_label,
        y_label,
        series,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Heading;
    use stubhead_core::Cell;

    fn trim_trailing_empty(row: &[Cell]) -> &[Cell] {
        let mut end = row.len();
        while end > 0 && row[end - 1] == Cell::Empty {
            end -= 1;
        }
        &row[..end]
    }

    fn sample_doc() -> Document {
        let mut table = Table::new(
            "Descriptive Statistics",
            vec![String::new(), "N".into(), "Mean".into()],
        );
        table.push_row(vec![
            Cell::Text("score".into()),
            Cell::Num(12.0, 0),
            Cell::Num(3.5, 2),
        ]);
        table.push_row(vec![
            Cell::Text("Valid N (listwise)".into()),
            Cell::Num(12.0, 0),
        ]);
        table.footnotes.push("a. measured in points.".into());

        let mut multi = Table::new("Crosstab", vec!["A".into(), "B".into(), "C".into()]);
        multi.push_row(vec![
            Cell::Num(1.0, 0),
            Cell::Text("two".into()),
            Cell::Empty,
        ]);
        multi.push_row(vec![
            Cell::Num(2.5, 1),
            Cell::Text("x & <y>".into()),
            Cell::Num(-4.0, 3),
        ]);

        Document::new()
            .with(DocItem::Heading(Heading {
                label: "Descriptives".into(),
                command: Some("Descriptives".into()),
                level: 1,
            }))
            .with(DocItem::Text(
                "Table: Reading free-form data from INLINE.".into(),
            ))
            .with(DocItem::Table(table))
            .with(DocItem::Heading(Heading {
                label: "Sub".into(),
                command: None,
                level: 2,
            }))
            .with(DocItem::Table(multi))
            .with(DocItem::PageBreak)
            .with(DocItem::Text("after break".into()))
    }

    #[test]
    fn spv_round_trip() {
        let doc = sample_doc();
        let bytes = write_spv(&doc).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        assert!(archive.contains(MANIFEST));
        assert_eq!(archive.get(MANIFEST), Some(&b"allowPivoting=true"[..]));
        let read = read_spv(&bytes).unwrap();
        assert_eq!(read.items.len(), doc.items.len());
        for (a, b) in read.items.iter().zip(doc.items.iter()) {
            match (a, b) {
                (DocItem::Heading(a), DocItem::Heading(b)) => {
                    assert_eq!(a.label, b.label);
                    assert_eq!(a.level, b.level);
                }
                (DocItem::Text(a), DocItem::Text(b)) => assert_eq!(a, b),
                (DocItem::Table(a), DocItem::Table(b)) => {
                    assert_eq!(a.title, b.title);
                    assert_eq!(a.footnotes, b.footnotes);
                    assert_eq!(a.column_titles, b.column_titles);
                    assert_eq!(a.rows.len(), b.rows.len());
                    for (ra, rb) in a.rows.iter().zip(b.rows.iter()) {
                        let ra = trim_trailing_empty(ra);
                        let rb = trim_trailing_empty(rb);
                        assert_eq!(ra, rb);
                    }
                }
                (DocItem::PageBreak, DocItem::PageBreak) => {}
                _ => panic!("item kind changed across round trip"),
            }
        }
    }

    #[test]
    fn structure_members_are_well_formed() {
        let bytes = write_spv(&sample_doc()).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        let mut last = "";
        for name in archive.names() {
            last = name;
            if name.starts_with("outputViewer") {
                let root = parse_xml(archive.get(name).unwrap()).unwrap();
                assert_eq!(root.name, "heading");
                let children: Vec<_> = root
                    .children
                    .iter()
                    .filter(|c| c.name != "label" && c.name != "pageSetup")
                    .collect();
                assert_eq!(children.len(), 1, "{name}");
                assert!(matches!(children[0].name.as_str(), "heading" | "container"));
            }
        }
        assert_eq!(last, MANIFEST);
    }

    #[test]
    fn malformed_input_returns_errors() {
        assert!(read_spv(b"garbage").is_err());
        // Valid zip, no structure members.
        let mut zip = ZipWriter::new(Vec::new());
        zip.add("META-INF/MANIFEST.MF", b"allowPivoting=true")
            .unwrap();
        let bytes = zip.finish().unwrap();
        assert!(read_spv(&bytes).is_err());

        // Valid zip with malformed XML.
        let mut zip = ZipWriter::new(Vec::new());
        zip.add("outputViewer0000000000.xml", b"<heading><label>x</label>")
            .unwrap();
        zip.add("META-INF/MANIFEST.MF", b"allowPivoting=true")
            .unwrap();
        let bytes = zip.finish().unwrap();
        assert!(read_spv(&bytes).is_err());

        // Table reference to a missing detail member.
        let xml = br#"<heading><label>Output</label><container><label>T</label><table type="table" tableId="1" subType="T"><tableStructure><dataPath>0000000001_lightTableData.bin</dataPath></tableStructure></table></container></heading>"#;
        let mut zip = ZipWriter::new(Vec::new());
        zip.add("outputViewer0000000000.xml", xml).unwrap();
        zip.add("META-INF/MANIFEST.MF", b"allowPivoting=true")
            .unwrap();
        let bytes = zip.finish().unwrap();
        assert!(read_spv(&bytes).is_err());

        // Truncated table member.
        let mut zip = ZipWriter::new(Vec::new());
        zip.add("outputViewer0000000000.xml", xml).unwrap();
        zip.add("0000000001_lightTableData.bin", &[1, 0, 3])
            .unwrap();
        zip.add("META-INF/MANIFEST.MF", b"allowPivoting=true")
            .unwrap();
        let bytes = zip.finish().unwrap();
        assert!(read_spv(&bytes).is_err());
    }

    #[test]
    fn heading_level_jump_is_an_error() {
        let doc = Document::new().with(DocItem::Heading(Heading {
            label: "deep".into(),
            command: None,
            level: 3,
        }));
        assert!(write_spv(&doc).is_err());
    }

    #[test]
    fn spv_charts_round_trip_losslessly() {
        let bar = Chart::new(ChartKind::Bar, "Sales & <Margins>", "Region", "USD")
            .with_subtitle("FY 2026")
            .with_series(ChartSeries {
                name: "Q1".into(),
                categories: vec!["North".into(), "South".into()],
                x: vec![],
                y: vec![12.5, -3.25],
            });
        let scatter = Chart::new(ChartKind::Scatter, "X vs Y", "X", "Y").with_series(ChartSeries {
            name: "Obs".into(),
            categories: vec![],
            x: vec![-2.5, 0.0, 4.75],
            y: vec![1.0, -3.5, 9.125],
        });
        let hist =
            Chart::new(ChartKind::Histogram, "Dist", "Val", "Count").with_series(ChartSeries {
                name: "Bins".into(),
                categories: vec!["0-10".into(), "10-20".into()],
                x: vec![5.0, 15.0],
                y: vec![7.0, 14.0],
            });
        let line = Chart::new(ChartKind::Line, "Trend", "Day", "Score").with_series(ChartSeries {
            name: "Run A".into(),
            categories: vec!["Mon".into(), "Tue".into()],
            x: vec![1.0, 2.0],
            y: vec![10.0, 20.0],
        });
        let boxplot = Chart::new(ChartKind::Boxplot, "Spread", "Group", "Value")
            .with_series(ChartSeries {
                name: "Control".into(),
                categories: vec![],
                x: vec![-5.0, 42.5],
                y: vec![1.0, 8.0, 14.0, 21.0, 30.0],
            })
            .with_series(ChartSeries {
                name: "Treatment".into(),
                categories: vec![],
                x: vec![],
                y: vec![3.0, 11.0, 17.5, 25.0, 34.0],
            });
        let qq = Chart::new(
            ChartKind::QqPlot,
            "Normal Q-Q",
            "Theoretical Quantiles",
            "Observed Values",
        )
        .with_series(ChartSeries {
            name: "Residuals".into(),
            categories: vec![],
            x: vec![-1.28, -0.52, 0.0, 0.52, 1.28],
            y: vec![-2.1, -0.8, 0.1, 0.9, 2.3],
        });

        let doc = Document::new()
            .with(DocItem::heading(1, "Charts"))
            .with(DocItem::Chart(bar.clone()))
            .with(DocItem::Chart(scatter.clone()))
            .with(DocItem::Chart(hist.clone()))
            .with(DocItem::Chart(line.clone()))
            .with(DocItem::Chart(boxplot.clone()))
            .with(DocItem::Chart(qq.clone()));

        let bytes = write_spv(&doc).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        assert!(archive.contains("0000000001_chart.xml"));
        assert!(archive.contains("0000000006_chart.xml"));
        let chart_xml = std::str::from_utf8(archive.get("0000000001_chart.xml").unwrap()).unwrap();
        assert!(chart_xml.contains("<svgPayload><svg "));

        let read = read_spv(&bytes).unwrap();
        assert_eq!(read.items, doc.items);
    }

    #[test]
    fn missing_chart_member_is_an_error() {
        let xml = br#"<heading><label>Output</label><container><label>C</label><graph commandName="Stubhead" VDPId="0000000001"><path>0000000001_chart.xml</path></graph></container></heading>"#;
        let mut zip = ZipWriter::new(Vec::new());
        zip.add("outputViewer0000000000.xml", xml).unwrap();
        zip.add(MANIFEST, b"allowPivoting=true").unwrap();
        let bytes = zip.finish().unwrap();
        assert!(read_spv(&bytes).is_err());
    }
}
