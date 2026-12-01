//! Small, defensive XML reader/writer helpers.
//!
//! SPV structure members are simple XML with one twist: the `html` element
//! carries a whole HTML document, either as CDATA or escaped text.  The parser
//! here builds a tree, ignores namespaces (matching on local names), and puts a
//! depth limit on nesting so hostile input cannot overflow the stack.

use stubhead_core::{Error, Result};

const MAX_DEPTH: usize = 256;
const MAX_NODES: usize = 1_000_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XmlNode {
    /// Local name, with any namespace prefix removed.
    pub name: String,
    /// Full element name as written, e.g. `vtb:table`.
    pub raw_name: String,
    pub attrs: Vec<(String, String)>,
    /// Character data belonging directly to this element.
    pub text: String,
    pub children: Vec<XmlNode>,
}

impl XmlNode {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name || n.rsplit(':').next() == Some(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.name == name)
    }

    /// All text below this element, in document order.
    pub fn deep_text(&self) -> String {
        let mut out = String::new();
        self.collect_text(&mut out);
        out
    }

    fn collect_text(&self, out: &mut String) {
        out.push_str(&self.text);
        for child in &self.children {
            child.collect_text(out);
        }
    }
}

fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_string()
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    nodes: usize,
}

/// Parses an XML document and returns its root element.
pub fn parse_xml(bytes: &[u8]) -> Result<XmlNode> {
    let text = String::from_utf8_lossy(bytes);
    let src = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut parser = Parser {
        src,
        pos: 0,
        nodes: 0,
    };
    parser.parse_document()
}

impl<'a> Parser<'a> {
    fn err(&self, message: impl Into<String>) -> Error {
        Error::format(self.pos as u64, message)
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn parse_document(&mut self) -> Result<XmlNode> {
        let mut stack: Vec<XmlNode> = Vec::new();
        let mut root: Option<XmlNode> = None;
        loop {
            if self.pos >= self.src.len() {
                break;
            }
            if let Some(lt) = self.rest().find('<') {
                if lt > 0 {
                    let chunk = &self.rest()[..lt];
                    self.append_text(chunk, &mut stack)?;
                    self.pos += lt;
                }
            } else {
                let chunk = self.rest();
                self.append_text(chunk, &mut stack)?;
                self.pos = self.src.len();
                break;
            }

            let rest = self.rest();
            if rest.starts_with("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| self.err("unterminated XML comment"))?;
                self.pos += end + 3;
            } else if rest.starts_with("<![CDATA[") {
                let end = rest
                    .find("]]>")
                    .ok_or_else(|| self.err("unterminated CDATA section"))?;
                let data = &rest[9..end];
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(data);
                }
                self.pos += end + 3;
            } else if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| self.err("unterminated processing instruction"))?;
                self.pos += end + 2;
            } else if rest.starts_with("<!") {
                // DOCTYPE or similar; entities are not expanded.
                let end = rest
                    .find('>')
                    .ok_or_else(|| self.err("unterminated declaration"))?;
                self.pos += end + 1;
            } else if rest.starts_with("</") {
                let end = rest
                    .find('>')
                    .ok_or_else(|| self.err("unterminated closing tag"))?;
                let raw = rest[2..end].trim();
                if raw.is_empty() {
                    return Err(self.err("empty closing tag"));
                }
                let Some(node) = stack.pop() else {
                    return Err(self.err("closing tag without an open element"));
                };
                if node.raw_name != raw && node.name != local_name(raw) {
                    return Err(self.err(format!(
                        "mismatched closing tag </{raw}> for <{}>",
                        node.raw_name
                    )));
                }
                if stack.is_empty() {
                    root = Some(node);
                } else {
                    stack.last_mut().unwrap().children.push(node);
                }
                self.pos += end + 1;
            } else {
                let (node, self_closing) = self.parse_start_tag()?;
                self.nodes += 1;
                if self.nodes > MAX_NODES {
                    return Err(self.err("XML document has too many elements"));
                }
                if self_closing {
                    if let Some(top) = stack.last_mut() {
                        top.children.push(node);
                    } else if root.is_none() {
                        root = Some(node);
                    } else {
                        return Err(self.err("multiple root elements"));
                    }
                } else {
                    if stack.len() >= MAX_DEPTH {
                        return Err(self.err("XML nesting is too deep"));
                    }
                    stack.push(node);
                }
            }
        }
        if !stack.is_empty() {
            return Err(self.err("unexpected end of XML document"));
        }
        root.ok_or_else(|| self.err("XML document has no root element"))
    }

    fn append_text(&mut self, chunk: &str, stack: &mut [XmlNode]) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        if let Some(top) = stack.last_mut() {
            top.text.push_str(&decode_entities(chunk));
        } else if !chunk.trim().is_empty() {
            return Err(self.err("text outside the root element"));
        }
        Ok(())
    }

    fn parse_start_tag(&mut self) -> Result<(XmlNode, bool)> {
        let rest = self.rest();
        debug_assert!(rest.starts_with('<'));
        let mut i = 1;
        let bytes = rest.as_bytes();
        let name_start = i;
        while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>') {
            i += 1;
        }
        if i == name_start {
            return Err(self.err("element name is missing"));
        }
        if !rest.is_char_boundary(i) {
            return Err(self.err("element name is not valid UTF-8"));
        }
        let raw_name = rest[name_start..i].to_string();
        let mut attrs = Vec::new();
        loop {
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(self.err("unterminated start tag"));
            }
            if bytes[i] == b'>' {
                i += 1;
                let self_closing = false;
                self.pos += i;
                return Ok((self.make_node(raw_name, attrs), self_closing));
            }
            if bytes[i] == b'/' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    i += 2;
                    self.pos += i;
                    return Ok((self.make_node(raw_name, attrs), true));
                }
                return Err(self.err("malformed self-closing tag"));
            }
            let attr_start = i;
            while i < bytes.len() && !matches!(bytes[i], b'=' | b' ' | b'\t' | b'\r' | b'\n' | b'>')
            {
                i += 1;
            }
            if i == attr_start {
                return Err(self.err("malformed attribute"));
            }
            if !rest.is_char_boundary(i) {
                return Err(self.err("attribute name is not valid UTF-8"));
            }
            let attr_name = rest[attr_start..i].to_string();
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'=' {
                return Err(self.err(format!("attribute {attr_name} has no value")));
            }
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
                return Err(self.err(format!("attribute {attr_name} is not quoted")));
            }
            let quote = bytes[i];
            i += 1;
            let value_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(self.err("unterminated attribute value"));
            }
            let value = decode_entities(&rest[value_start..i]);
            attrs.push((attr_name, value));
            i += 1;
        }
    }

    fn make_node(&self, raw_name: String, attrs: Vec<(String, String)>) -> XmlNode {
        XmlNode {
            name: local_name(&raw_name),
            raw_name,
            attrs,
            text: String::new(),
            children: Vec::new(),
        }
    }
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let window = rest
            .char_indices()
            .nth(12)
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        let Some(semi) = rest[..window].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let replacement = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)),
        };
        match replacement {
            Some(c) => {
                out.push(c);
            }
            None => {
                if let Some(dec) = entity.strip_prefix('#') {
                    match dec.parse::<u32>().ok().and_then(char::from_u32) {
                        Some(c) => out.push(c),
                        None => out.push('&'),
                    }
                } else {
                    out.push('&');
                }
            }
        }
        if replacement.is_some() || entity.starts_with('#') {
            rest = &rest[semi + 1..];
        } else {
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

pub fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Extracts visible text from the light HTML dialect SPV stores in `html`
/// elements.  `<head>`-only content (the CSS block) is dropped, `<br>` and
/// block-level tags become line breaks, and entities are decoded.
pub fn html_to_text(html: &str) -> String {
    if !html.contains('<') {
        return html.trim().to_string();
    }
    let mut out = String::new();
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&decode_entities(&rest[..lt]));
        rest = &rest[lt..];
        if rest.starts_with("<!--") {
            if let Some(end) = rest.find("-->") {
                rest = &rest[end + 3..];
            } else {
                break;
            }
            continue;
        }
        let Some(end) = rest.find('>') else {
            break;
        };
        let inner = rest[1..end].trim();
        let name: String = inner
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let closing = inner.starts_with('/');
        rest = &rest[end + 1..];
        match name.as_str() {
            "head" if !closing => {
                if let Some(end) = rest.to_ascii_lowercase().find("</head>") {
                    rest = &rest[end + 7..];
                } else {
                    break;
                }
            }
            "style" | "script" if !closing => {
                let needle = format!("</{name}>");
                if let Some(end) = rest.to_ascii_lowercase().find(&needle) {
                    rest = &rest[end + needle.len()..];
                } else {
                    break;
                }
            }
            "br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                out.push('\n');
            }
            _ => {}
        }
    }
    out.push_str(&decode_entities(rest));
    // Normalise line endings and trim blank lines around the text.
    let mut lines: Vec<&str> = out.lines().map(|l| l.trim_end()).collect();
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaced_tree() {
        let doc = parse_xml(
            br#"<?xml version="1.0"?>
            <heading xmlns:vtx="x"><label>Output</label>
            <container visibility="visible"><label>Title</label>
            <vtx:text type="title"><html><![CDATA[<BR>Hello & bye]]></html></vtx:text>
            </container></heading>"#,
        )
        .unwrap();
        assert_eq!(doc.name, "heading");
        assert_eq!(doc.child("label").unwrap().text, "Output");
        let container = doc.child("container").unwrap();
        assert_eq!(container.attr("visibility"), Some("visible"));
        let text = container.child("text").unwrap();
        let html = text.child("html").unwrap();
        assert!(html.text.contains("<BR>Hello & bye"));
    }

    #[test]
    fn cd_outside_root_is_an_error() {
        assert!(parse_xml(b"junk<heading/>").is_err());
        assert!(parse_xml(b"<a><b></a>").is_err());
        assert!(parse_xml(b"<a>").is_err());
        assert!(parse_xml(b"").is_err());
        assert!(parse_xml(b"<a></b>").is_err());
        assert!(parse_xml(b"<a x=1></a>").is_err());
    }

    #[test]
    fn html_text_strips_markup_and_css() {
        let s = "<html><head><style type=\"text/css\">p { color: red }</style></head><BR>Descriptives</html>";
        assert_eq!(html_to_text(s), "Descriptives");
        assert_eq!(html_to_text("plain text"), "plain text");
        assert_eq!(html_to_text("a <b>bold</b> word"), "a bold word");
    }

    #[test]
    fn escaping_round_trips() {
        let s = "a & b < c > d \"quoted\"";
        let xml = format!("<r>{}</r>", escape_text(s));
        let node = parse_xml(xml.as_bytes()).unwrap();
        assert_eq!(node.text, s);
    }
}
