//! #578: add or remove ONE `<Item>` in a production class's `XData ProductionDefinition`, as a text
//! edit, so everything else in the class stays byte-for-byte what it was.
//!
//! WHY THIS EXISTS. #408 made `iris_production_item` save the production class, by calling
//! `Ens.Config.Production.SaveToClass()`. That method REGENERATES the XData from the configuration
//! objects. Measured on IRIS for Health 2026.1 against a scratch production holding four items and
//! three XML comments: after one `add` and one `remove` the class had lost every comment, the
//! `///` doc comment above the XData, and every `<Item>` had gained
//! `Foreground="false" Comment="" LogTraceEvents="false" Schedule=""`. The control that separates
//! the regeneration from the compile: writing the original text back with a PUT and compiling it
//! left the class identical to what was written, so the loss is `SaveToClass`, not the compile.
//!
//! The compile still matters, and is why the class has to be saved at all (#408): the XData is what
//! a compile replays into the live configuration, so a class that kept the old item list would undo
//! the change on the next compile. This module keeps that property and drops the regeneration.
//!
//! This file is the PURE half: locate the XData, find the top-level `<Item>` elements, and produce
//! the new class text. It never answers a question it could not answer: a class it cannot read as a
//! production definition is `Err(reason)`, never an unchanged text and never a regenerated one.

use std::collections::BTreeMap;

/// What the edit amounts to for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XDataEdit {
    /// The class text with exactly the one element added or removed.
    Edited(String),
    /// The class already says what the caller wants, so there is nothing to write. Carries why.
    /// For `remove`: the XData has no such element, so the class already matches the configuration.
    NoChange(String),
    /// The XData disagrees with the configuration in a way a text edit must not paper over (an
    /// element of that name is already there, or the name is there more than once). Carries why.
    Conflict(String),
}

/// An item to add. Everything is optional except the identity, because the XData is a delta over
/// `Ens.Config.Item`'s own defaults: an attribute left out replays as the default the generator's
/// `%New()` also produced, so writing defaults out would only re-create the noise #578 is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItem {
    pub name: String,
    pub class_name: String,
    pub enabled: bool,
    pub pool_size: Option<i64>,
    pub category: Option<String>,
    /// `(target, name, value)`, written in the order given.
    pub settings: Vec<(String, String, String)>,
}

/// One top-level `<Item>` found in the XData, as byte offsets into the whole class text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ItemSpan {
    start: usize,
    end: usize,
    name: Option<String>,
}

struct Parsed {
    items: Vec<ItemSpan>,
    /// Offset of the `<` of `</Production>`.
    production_close: usize,
}

/// The XML body of `XData ProductionDefinition`: byte offsets into the class text.
fn locate_xdata(text: &str) -> Result<(usize, usize), String> {
    let mut offset = 0usize;
    let mut found: Vec<usize> = Vec::new();
    let lines: Vec<(usize, &str)> = text
        .split('\n')
        .map(|l| {
            let o = offset;
            offset += l.len() + 1;
            (o, l)
        })
        .collect();
    for (i, (_, l)) in lines.iter().enumerate() {
        let mut words = l.split_whitespace();
        let (a, b) = (words.next(), words.next());
        if let (Some(a), Some(b)) = (a, b) {
            // `XData` and the block name are matched as the compiler does, case-blind; the line
            // must START with them, so a `///` comment mentioning the block never matches.
            let b = b.split('[').next().unwrap_or(b);
            if a.eq_ignore_ascii_case("XData") && b == "ProductionDefinition" {
                found.push(i);
            }
        }
    }
    let i =
        match found.len() {
            0 => return Err(
                "the class has no `XData ProductionDefinition` block, so there is no production \
                 definition to edit"
                    .to_string(),
            ),
            1 => found[0],
            n => {
                return Err(format!(
                    "the class declares `XData ProductionDefinition` {n} times; refusing to guess \
                 which one is the production"
                ))
            }
        };
    // The block opens with a line that is exactly `{`.
    let brace = lines
        .iter()
        .enumerate()
        .skip(i + 1)
        .find(|(_, (_, l))| !l.trim().is_empty());
    let Some((bi, (_, bl))) = brace else {
        return Err("`XData ProductionDefinition` is the last thing in the class: no body".into());
    };
    if bl.trim() != "{" {
        return Err(format!(
            "expected the `{{` that opens the XData body on the line after its declaration, found {:?}",
            bl.trim()
        ));
    }
    let body_start = lines
        .get(bi + 1)
        .map(|(o, _)| *o)
        .ok_or_else(|| "the XData body is empty".to_string())?;
    // It closes at the first line that is exactly `}` in column 0 (the class members are at
    // column 0 too, but the XData body is XML and cannot hold a lone `}` line before its end).
    let close = lines
        .iter()
        .skip(bi + 1)
        .find(|(_, l)| l.trim_end() == "}")
        .map(|(o, _)| *o);
    let Some(body_end) = close else {
        return Err("the XData body is never closed by a `}` line".into());
    };
    Ok((body_start, body_end))
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';') else {
            out.push_str(rest);
            return out;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The value of attribute `want` in the text of one start tag (everything between `<` and `>`).
fn attribute(tag: &str, want: &str) -> Option<String> {
    attribute_span(tag, want).map(|(vs, ve)| decode_entities(&tag[vs..ve]))
}

/// Where the RAW value of attribute `want` sits in `tag`: byte offsets of the text between the
/// quotes. #595 edits a value in place, so it needs the position, not only the value.
fn attribute_span(tag: &str, want: &str) -> Option<(usize, usize)> {
    let b = tag.as_bytes();
    let mut i = 0;
    // skip the element name
    while i < b.len() && !b[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let ns = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let name = &tag[ns..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || (b[i] != b'"' && b[i] != b'\'') {
            return None;
        }
        let q = b[i];
        let vs = i + 1;
        let ve = tag[vs..].find(q as char).map(|k| vs + k)?;
        if name == want {
            return Some((vs, ve));
        }
        i = ve + 1;
    }
    None
}

/// Walk the XML body and report the top-level `<Item>` spans. Comments and CDATA are skipped, so an
/// `<Item Name="X">` inside a comment is a comment and is never matched.
fn scan(text: &str, from: usize, to: usize) -> Result<Parsed, String> {
    let xml = &text[from..to];
    let mut stack: Vec<String> = Vec::new();
    let mut items: Vec<ItemSpan> = Vec::new();
    let mut open_item: Option<(usize, Option<String>)> = None;
    let mut production_close: Option<usize> = None;
    let mut root_seen = false;
    let mut i = 0usize;
    while let Some(k) = xml[i..].find('<') {
        let at = i + k;
        let rest = &xml[at..];
        if rest.starts_with("<!--") {
            let e = rest
                .find("-->")
                .ok_or("an XML comment in the XData is never closed")?;
            i = at + e + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let e = rest
                .find("]]>")
                .ok_or("a CDATA section in the XData is never closed")?;
            i = at + e + 3;
            continue;
        }
        if rest.starts_with("<?") {
            let e = rest
                .find("?>")
                .ok_or("a processing instruction in the XData is never closed")?;
            i = at + e + 2;
            continue;
        }
        // find the `>` that ends this tag, honouring quoted attribute values
        let mut j = 1usize;
        let rb = rest.as_bytes();
        let mut quote: Option<u8> = None;
        let mut end: Option<usize> = None;
        while j < rb.len() {
            let c = rb[j];
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == b'"' || c == b'\'' => quote = Some(c),
                None if c == b'>' => {
                    end = Some(j);
                    break;
                }
                None => {}
            }
            j += 1;
        }
        let end = end.ok_or("a tag in the XData is never closed with `>`")?;
        let tag = &rest[1..end];
        let abs_end = from + at + end + 1;
        if let Some(close) = tag.strip_prefix('/') {
            let name = close.trim();
            match stack.pop() {
                Some(open) if open == name => {}
                other => {
                    return Err(format!(
                        "the XData is not well-formed: `</{name}>` closes {other:?}"
                    ))
                }
            }
            if name == "Item" && stack.len() == 1 {
                if let Some((s, n)) = open_item.take() {
                    items.push(ItemSpan {
                        start: s,
                        end: abs_end,
                        name: n,
                    });
                }
            }
            if name == "Production" && stack.is_empty() {
                production_close = Some(from + at);
            }
        } else {
            let self_closing = tag.ends_with('/');
            let name: String = tag
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '/')
                .collect();
            if stack.is_empty() {
                if root_seen {
                    return Err("the XData has more than one root element".into());
                }
                if name != "Production" {
                    return Err(format!(
                        "the XData root element is <{name}>, not <Production>"
                    ));
                }
                root_seen = true;
            }
            if name == "Item" && stack.len() == 1 {
                let n = attribute(tag, "Name");
                if self_closing {
                    items.push(ItemSpan {
                        start: from + at,
                        end: abs_end,
                        name: n,
                    });
                } else {
                    open_item = Some((from + at, n));
                }
            }
            if !self_closing {
                stack.push(name);
            }
        }
        i = at + end + 1;
    }
    if !stack.is_empty() {
        return Err(format!(
            "the XData is not well-formed: <{}> is never closed",
            stack.last().cloned().unwrap_or_default()
        ));
    }
    let production_close =
        production_close.ok_or("the XData has no closing </Production> to edit against")?;
    Ok(Parsed {
        items,
        production_close,
    })
}

fn parse(text: &str) -> Result<Parsed, String> {
    let (from, to) = locate_xdata(text)?;
    scan(text, from, to)
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

fn escape_attr(s: &str) -> Result<String, String> {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("&#10;"),
            '\r' => o.push_str("&#13;"),
            '\t' => o.push_str("&#9;"),
            c if (c as u32) < 0x20 => {
                return Err(format!(
                    "{s:?} holds the control character U+{:04X}, which an XML 1.0 document cannot carry",
                    c as u32
                ))
            }
            '\u{FFFE}' | '\u{FFFF}' => {
                return Err(format!(
                    "{s:?} holds the non-character U+{:04X}, which an XML 1.0 document cannot carry",
                    c as u32
                ))
            }
            c => o.push(c),
        }
    }
    Ok(o)
}

fn escape_text(s: &str) -> Result<String, String> {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\r' => o.push_str("&#13;"),
            '\n' | '\t' => o.push(c),
            c if (c as u32) < 0x20 => {
                return Err(format!(
                    "a setting value holds the control character U+{:04X}, which an XML 1.0 document cannot carry",
                    c as u32
                ))
            }
            '\u{FFFE}' | '\u{FFFF}' => {
                return Err(format!(
                    "{s:?} holds the non-character U+{:04X}, which an XML 1.0 document cannot carry",
                    c as u32
                ))
            }
            c => o.push(c),
        }
    }
    Ok(o)
}

const SETTING_INDENT: &str = "  ";

/// The `<Item>` element for `item`, as lines, in the layout the Portal writes (an `<Item>` with
/// children is `<Item …>` / `<Setting …>` / `</Item>`).
pub fn render_item(item: &NewItem, indent: &str) -> Result<String, String> {
    let mut open = format!("{indent}<Item Name=\"{}\"", escape_attr(&item.name)?);
    if let Some(c) = item.category.as_deref().filter(|c| !c.is_empty()) {
        open.push_str(&format!(" Category=\"{}\"", escape_attr(c)?));
    }
    open.push_str(&format!(
        " ClassName=\"{}\"",
        escape_attr(&item.class_name)?
    ));
    if let Some(p) = item.pool_size {
        open.push_str(&format!(" PoolSize=\"{p}\""));
    }
    open.push_str(&format!(" Enabled=\"{}\"", item.enabled));
    let mut out = String::new();
    if item.settings.is_empty() {
        out.push_str(&open);
        out.push_str(" />");
        return Ok(out);
    }
    out.push_str(&open);
    out.push_str(">\n");
    let inner = format!("{indent}{SETTING_INDENT}");
    for (target, name, value) in &item.settings {
        out.push_str(&format!(
            "{inner}<Setting Target=\"{}\" Name=\"{}\">{}</Setting>\n",
            escape_attr(target)?,
            escape_attr(name)?,
            escape_text(value)?
        ));
    }
    out.push_str(&format!("{indent}</Item>"));
    Ok(out)
}

/// Add `item` as the last child of `<Production>`.
///
/// `Err` means the class is not in a shape this edit understands (or the item cannot be written as
/// XML); the caller must refuse, not fall back to regenerating.
pub fn plan_add(class_text: &str, item: &NewItem) -> Result<XDataEdit, String> {
    let parsed = parse(class_text)?;
    let same: Vec<&ItemSpan> = parsed
        .items
        .iter()
        .filter(|s| s.name.as_deref() == Some(item.name.as_str()))
        .collect();
    if !same.is_empty() {
        return Ok(XDataEdit::Conflict(format!(
            "the XData already holds {} <Item Name=\"{}\"> element(s); it was not overwritten",
            same.len(),
            item.name
        )));
    }
    let close = parsed.production_close;
    let ls = line_start(class_text, close);
    if !class_text[ls..close].trim().is_empty() {
        return Err(
            "the closing </Production> shares its line with other markup, so there is no line \
             to insert the new <Item> before"
                .into(),
        );
    }
    // Same indentation as the last existing item; otherwise one level inside </Production>.
    let indent = match parsed.items.last() {
        Some(last) => {
            let s = line_start(class_text, last.start);
            let pre = &class_text[s..last.start];
            if pre.trim().is_empty() {
                pre.to_string()
            } else {
                "  ".to_string()
            }
        }
        None => format!("{}  ", &class_text[ls..close]),
    };
    let element = render_item(item, &indent)?;
    let mut out = String::with_capacity(class_text.len() + element.len() + 1);
    out.push_str(&class_text[..ls]);
    out.push_str(&element);
    out.push('\n');
    out.push_str(&class_text[ls..]);
    Ok(XDataEdit::Edited(out))
}

/// Remove the one `<Item Name="name">` element and nothing else (a comment above it stays).
pub fn plan_remove(class_text: &str, name: &str) -> Result<XDataEdit, String> {
    let parsed = parse(class_text)?;
    let hits: Vec<&ItemSpan> = parsed
        .items
        .iter()
        .filter(|s| s.name.as_deref() == Some(name))
        .collect();
    match hits.len() {
        0 => Ok(XDataEdit::NoChange(format!(
            "the XData has no <Item Name=\"{name}\"> element, so the class already matches the \
             configuration without it"
        ))),
        1 => {
            let h = hits[0];
            let ls = line_start(class_text, h.start);
            let after = &class_text[h.end..];
            let eol = after.find('\n');
            let tail_blank = match eol {
                Some(e) => after[..e].trim().is_empty(),
                None => after.trim().is_empty(),
            };
            let (from, to) = if class_text[ls..h.start].trim().is_empty() && tail_blank {
                (ls, eol.map(|e| h.end + e + 1).unwrap_or(class_text.len()))
            } else {
                (h.start, h.end)
            };
            let mut out = String::with_capacity(class_text.len());
            out.push_str(&class_text[..from]);
            out.push_str(&class_text[to..]);
            Ok(XDataEdit::Edited(out))
        }
        n => Ok(XDataEdit::Conflict(format!(
            "the XData holds {n} <Item Name=\"{name}\"> elements; refusing to guess which to remove"
        ))),
    }
}

// ─── #595: edits INSIDE one item: its `Enabled` attribute and its `<Setting>` children ────────────

/// The one `<Item Name="name">`, or why there is not exactly one.
fn the_item<'a>(parsed: &'a Parsed, name: &str) -> Result<&'a ItemSpan, XDataEdit> {
    let hits: Vec<&ItemSpan> = parsed
        .items
        .iter()
        .filter(|s| s.name.as_deref() == Some(name))
        .collect();
    match hits.len() {
        1 => Ok(hits[0]),
        0 => Err(XDataEdit::Conflict(format!(
            "the XData has no <Item Name=\"{name}\"> element although the configuration has the \
             item, so the class and the configuration already disagree; the class was not edited"
        ))),
        n => Err(XDataEdit::Conflict(format!(
            "the XData holds {n} <Item Name=\"{name}\"> elements; refusing to guess which to edit"
        ))),
    }
}

/// The end (exclusive, after `>`) of the start tag that begins at `start`, honouring quotes.
fn tag_end(text: &str, start: usize) -> Result<usize, String> {
    let b = text.as_bytes();
    let mut quote: Option<u8> = None;
    let mut j = start + 1;
    while j < b.len() {
        let c = b[j];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return Ok(j + 1),
            None => {}
        }
        j += 1;
    }
    Err("a tag in the XData is never closed with `>`".into())
}

/// Where a new attribute goes in the start tag `[start, end)`: after its last non-blank character
/// before `>` or `/>`.
fn attribute_insert_at(text: &str, start: usize, end: usize) -> usize {
    let mut k = end - 1; // the `>`
    if k > start && text.as_bytes()[k - 1] == b'/' {
        k -= 1;
    }
    let mut p = k;
    while p > start && text.as_bytes()[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    p
}

fn parse_enabled(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// Set the `Enabled` attribute of the one `<Item Name="name">`, and change nothing else.
///
/// An item with no `Enabled` attribute gets one written out, whichever value is asked for: what an
/// absent attribute replays as is `Ens.Config.Item`'s default, and the edit should not depend on it.
pub fn plan_set_enabled(class_text: &str, name: &str, enabled: bool) -> Result<XDataEdit, String> {
    let parsed = parse(class_text)?;
    let item = match the_item(&parsed, name) {
        Ok(i) => i,
        Err(edit) => return Ok(edit),
    };
    let open_end = tag_end(class_text, item.start)?;
    let tag = &class_text[item.start + 1..open_end - 1];
    let word = if enabled { "true" } else { "false" };
    let mut out = String::with_capacity(class_text.len() + 20);
    match attribute_span(tag, "Enabled") {
        Some((vs, ve)) => {
            let raw = &tag[vs..ve];
            match parse_enabled(raw) {
                Some(now) if now == enabled => {
                    return Ok(XDataEdit::NoChange(format!(
                        "<Item Name=\"{name}\"> already says Enabled=\"{raw}\""
                    )))
                }
                Some(_) => {}
                None => {
                    return Err(format!(
                    "<Item Name=\"{name}\"> has Enabled=\"{raw}\", which is neither true nor false"
                ))
                }
            }
            let (a, b) = (item.start + 1 + vs, item.start + 1 + ve);
            out.push_str(&class_text[..a]);
            out.push_str(word);
            out.push_str(&class_text[b..]);
        }
        None => {
            let at = attribute_insert_at(class_text, item.start, open_end);
            out.push_str(&class_text[..at]);
            out.push_str(&format!(" Enabled=\"{word}\""));
            out.push_str(&class_text[at..]);
        }
    }
    Ok(XDataEdit::Edited(out))
}

/// One `<Setting>` child of an item.
struct SettingSpan {
    start: usize,
    end: usize,
    /// The text between the start and the end tag; `None` for `<Setting … />`.
    content: Option<(usize, usize)>,
    target: Option<String>,
    name: Option<String>,
}

/// The `<Setting>` children of `item` (an element with content), and where `</Item>` starts.
fn settings_of(text: &str, item: &ItemSpan) -> Result<(Vec<SettingSpan>, usize), String> {
    let open_end = tag_end(text, item.start)?;
    let close = text[..item.end]
        .rfind("</Item")
        .filter(|c| *c >= open_end)
        .ok_or("an <Item> element with children has no </Item>")?;
    let mut found = Vec::new();
    let mut depth = 0usize;
    let mut open: Option<(usize, usize, Option<String>, Option<String>)> = None;
    let mut i = open_end;
    while let Some(k) = text[i..close].find('<') {
        let at = i + k;
        let rest = &text[at..close];
        for (opener, closer) in [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")] {
            if rest.starts_with(opener) {
                let e = rest
                    .find(closer)
                    .ok_or("a comment or CDATA section inside an <Item> is never closed")?;
                i = at + e + closer.len();
            }
        }
        if i > at {
            continue;
        }
        let end = tag_end(text, at)?;
        let tag = &text[at + 1..end - 1];
        if let Some(closing) = tag.strip_prefix('/') {
            depth = depth
                .checked_sub(1)
                .ok_or("the XData is not well-formed inside an <Item>")?;
            if depth == 0 && closing.trim() == "Setting" {
                if let Some((s, cs, t, n)) = open.take() {
                    found.push(SettingSpan {
                        start: s,
                        end,
                        content: Some((cs, at)),
                        target: t,
                        name: n,
                    });
                }
            }
        } else {
            let self_closing = tag.ends_with('/');
            let el: String = tag
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '/')
                .collect();
            if depth == 0 && el == "Setting" {
                let (t, n) = (attribute(tag, "Target"), attribute(tag, "Name"));
                if self_closing {
                    found.push(SettingSpan {
                        start: at,
                        end,
                        content: None,
                        target: t,
                        name: n,
                    });
                } else {
                    open = Some((at, end, t, n));
                }
            }
            if !self_closing {
                depth += 1;
            }
        }
        i = end;
    }
    Ok((found, close))
}

/// Write `settings` (`(target, name, value)`) into the one `<Item Name="name">`: an existing
/// `<Setting>` gets its value replaced in place, a new one is added as the item's last child.
/// Nothing else in the class changes — not the other settings, not a comment, not the layout.
pub fn plan_set_settings(
    class_text: &str,
    name: &str,
    settings: &[(String, String, String)],
) -> Result<XDataEdit, String> {
    let parsed = parse(class_text)?;
    let item = match the_item(&parsed, name) {
        Ok(i) => i,
        Err(edit) => return Ok(edit),
    };
    let open_end = tag_end(class_text, item.start)?;
    let item_indent = {
        let ls = line_start(class_text, item.start);
        let pre = &class_text[ls..item.start];
        if pre.trim().is_empty() {
            pre.to_string()
        } else {
            String::new()
        }
    };
    let new_line = |indent: &str, t: &str, n: &str, v: &str| -> Result<String, String> {
        Ok(format!(
            "{indent}<Setting Target=\"{}\" Name=\"{}\">{}</Setting>",
            escape_attr(t)?,
            escape_attr(n)?,
            escape_text(v)?
        ))
    };
    // A self-closing item has no children: it becomes `<Item …>` + the settings + `</Item>`.
    if class_text[..open_end].ends_with("/>") && open_end == item.end {
        let inner = format!("{item_indent}{SETTING_INDENT}");
        let mut lines = Vec::new();
        for (t, n, v) in settings {
            lines.push(new_line(&inner, t, n, v)?);
        }
        let at = attribute_insert_at(class_text, item.start, open_end);
        let mut out = String::with_capacity(class_text.len() + 200);
        out.push_str(&class_text[..at]);
        out.push_str(">\n");
        out.push_str(&lines.join("\n"));
        out.push('\n');
        out.push_str(&item_indent);
        out.push_str("</Item>");
        out.push_str(&class_text[open_end..]);
        return Ok(XDataEdit::Edited(out));
    }
    let (children, close) = settings_of(class_text, item)?;
    // Edits as (from, to, replacement), applied from the end so earlier offsets stay valid.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut added: Vec<String> = Vec::new();
    let inner = match children.last() {
        Some(last) => {
            let ls = line_start(class_text, last.start);
            let pre = &class_text[ls..last.start];
            if pre.trim().is_empty() {
                pre.to_string()
            } else {
                format!("{item_indent}{SETTING_INDENT}")
            }
        }
        None => format!("{item_indent}{SETTING_INDENT}"),
    };
    for (t, n, v) in settings {
        if children
            .iter()
            .any(|c| c.name.as_deref() == Some(n.as_str()) && c.target.is_none())
        {
            return Err(format!(
                "<Item Name=\"{name}\"> has a <Setting Name=\"{n}\"> with no Target, so it cannot \
                 be told apart from the one being written"
            ));
        }
        let same: Vec<&SettingSpan> = children
            .iter()
            .filter(|c| c.name.as_deref() == Some(n.as_str()) && c.target.as_deref() == Some(t))
            .collect();
        match same.as_slice() {
            [] => added.push(new_line(&inner, t, n, v)?),
            [one] => {
                let value = escape_text(v)?;
                match one.content {
                    Some((cs, ce)) => {
                        if decode_entities(&class_text[cs..ce]) != *v {
                            edits.push((cs, ce, value));
                        }
                    }
                    None => {
                        let tag_text = &class_text[one.start..one.end];
                        let open = tag_text
                            .trim_end_matches('>')
                            .trim_end_matches('/')
                            .trim_end();
                        edits.push((one.start, one.end, format!("{open}>{value}</Setting>")));
                    }
                }
            }
            many => {
                return Ok(XDataEdit::Conflict(format!(
                    "<Item Name=\"{name}\"> holds {} <Setting Target=\"{t}\" Name=\"{n}\"> \
                     elements; refusing to guess which to edit",
                    many.len()
                )))
            }
        }
    }
    if !added.is_empty() {
        let ls = line_start(class_text, close);
        if !class_text[ls..close].trim().is_empty() {
            return Err(format!(
                "the </Item> of {name} shares its line with other markup, so there is no line to \
                 add a <Setting> before"
            ));
        }
        let mut block = added.join("\n");
        block.push('\n');
        edits.push((ls, ls, block));
    }
    if edits.is_empty() {
        return Ok(XDataEdit::NoChange(format!(
            "<Item Name=\"{name}\"> already holds every setting with that value"
        )));
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = class_text.to_string();
    for (from, to, with) in edits {
        out.replace_range(from..to, &with);
    }
    Ok(XDataEdit::Edited(out))
}

/// Helper for callers that carry settings in a map: sorted by key so the text is deterministic.
pub fn settings_in_order(
    settings: &std::collections::HashMap<String, String>,
    resolve: impl Fn(&str) -> (&'static str, String),
) -> Vec<(String, String, String)> {
    let sorted: BTreeMap<&String, &String> = settings.iter().collect();
    sorted
        .into_iter()
        .map(|(k, v)| {
            let (target, name) = resolve(k);
            (target.to_string(), name, v.clone())
        })
        .collect()
}

// ─── the I/O half: read the class, write it back, compile it ─────────────────────────────────────

use crate::iris::connection::IrisConnection;
use crate::tools::doc::{classify_document_write, doc_content_to_string, DocumentWrite};

/// The class document name for a production.
pub fn class_doc_name(production: &str) -> String {
    format!("{production}.cls")
}

/// Why a class could not be edited as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassEditError {
    /// The server answered 404 for the class document. NOT "the production has no class": a
    /// production that does not exist at all reads the same, and the generator is what says which.
    ClassMissing(String),
    /// Anything else: unreadable, or not a production definition this edit understands.
    Unusable(String),
}

impl ClassEditError {
    pub fn reason(&self) -> &str {
        match self {
            ClassEditError::ClassMissing(r) | ClassEditError::Unusable(r) => r,
        }
    }
}

/// Read the production class source. `Err` is "could not read", never an empty class.
pub async fn read_class_text(
    iris: &IrisConnection,
    client: &reqwest::Client,
    production: &str,
    namespace: &str,
) -> Result<String, ClassEditError> {
    use ClassEditError::{ClassMissing, Unusable};
    let name = class_doc_name(production);
    let url = iris.versioned_ns_url(namespace, &format!("/doc/{}", urlencoding::encode(&name)));
    let resp = client
        .get(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
        .map_err(|e| Unusable(format!("could not read {name}: {e}")))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(ClassMissing(format!(
            "could not read {name}: HTTP {status}"
        )));
    }
    if !status.is_success() {
        return Err(Unusable(format!("could not read {name}: HTTP {status}")));
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| {
        Unusable(format!(
            "could not read {name}: the answer was not JSON ({e})"
        ))
    })?;
    if !body["result"]["content"].is_array() {
        return Err(Unusable(format!(
            "could not read {name}: the answer carried no document content"
        )));
    }
    let text = doc_content_to_string(&body);
    if text.trim().is_empty() {
        return Err(Unusable(format!(
            "could not read {name}: the document is empty"
        )));
    }
    Ok(text)
}

/// Write the production class and compile it. The write goes through the same classification
/// `iris_doc mode=put` uses: a refused document answers 2xx with an EMPTY `status.errors` and the
/// refusal in `result.status` (#566), so the HTTP code alone proves nothing.
///
/// `Ok(())` means stored AND compiled. `Err(reason)` says which half failed, because the two leave
/// different states behind: a refused write left the class as it was, a failed compile left the new
/// text stored but not compiled.
pub async fn store_class_text(
    iris: &IrisConnection,
    client: &reqwest::Client,
    production: &str,
    namespace: &str,
    text: &str,
) -> Result<(), String> {
    write_class_text(iris, client, production, namespace, text)
        .await
        .map_err(|e| e.reason().to_string())
}

/// #596: why a class write did not end in a compiled class. The three cases call for different
/// things: only a class that is STORED and DOES NOT COMPILE may be rolled back. One whose compile
/// did not answer may still be compiling, and writing the old text over it would race that compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassWriteError {
    /// Nothing was stored: the class is as it was.
    NotStored(String),
    /// Stored, and the compile answered with errors.
    DoesNotCompile(String),
    /// Stored or maybe stored, and whether it compiled is not known.
    Uncertain(String),
}

impl ClassWriteError {
    pub fn reason(&self) -> &str {
        match self {
            ClassWriteError::NotStored(r)
            | ClassWriteError::DoesNotCompile(r)
            | ClassWriteError::Uncertain(r) => r,
        }
    }
}

/// [`store_class_text`], with the outcome kept apart by kind (#596).
pub async fn write_class_text(
    iris: &IrisConnection,
    client: &reqwest::Client,
    production: &str,
    namespace: &str,
    text: &str,
) -> Result<(), ClassWriteError> {
    use ClassWriteError::{DoesNotCompile, NotStored, Uncertain};
    let name = class_doc_name(production);
    let lines: Vec<&str> = text.lines().collect();
    let url = iris.versioned_ns_url(
        namespace,
        &format!("/doc/{}?ignoreConflict=1", urlencoding::encode(&name)),
    );
    let put_body = serde_json::json!({"enc": false, "content": lines});
    let resp = crate::tools::concurrency::send_with_retry(
        || {
            client
                .put(&url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&put_body)
        },
        false,
    )
    .await
    .map_err(|e| {
        if crate::tools::concurrency::may_have_reached_iris(&e) {
            // #598: it may have been stored; it was not sent again.
            Uncertain(crate::tools::concurrency::unanswered(
                &format!("the write of {name}"),
                &e,
            ))
        } else {
            NotStored(format!("the write of {name} did not reach IRIS: {e}"))
        }
    })?;
    if !resp.status().is_success() {
        return Err(NotStored(format!(
            "the write of {name} was refused: HTTP {}; the class is unchanged",
            resp.status()
        )));
    }
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    match classify_document_write(&body) {
        DocumentWrite::Stored => {}
        DocumentWrite::Refused(why) => {
            return Err(NotStored(format!(
                "{name} was refused and not stored: {why}"
            )));
        }
        DocumentWrite::Unreported => {
            return Err(Uncertain(format!(
                "the server answered the write of {name} with no outcome, so whether it is stored \
                 is unknown"
            )));
        }
    }
    let compile_url = iris.versioned_ns_url(namespace, "/action/compile?flags=cuk");
    let compile_body = serde_json::json!([name]);
    let _permit = crate::tools::concurrency::compile_gate().acquire().await;
    let resp = crate::tools::concurrency::send_with_retry(
        || {
            client
                .post(&compile_url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&compile_body)
        },
        true,
    )
    .await
    .map_err(|e| {
        if crate::tools::concurrency::may_have_reached_iris(&e) {
            Uncertain(format!(
                "{name} was stored, and {}",
                crate::tools::concurrency::unanswered("its compile", &e)
            ))
        } else {
            // Stored, not compiled: no compile ran, so nothing is racing a restore — but nothing
            // says the text does not compile either, so it is not rolled back as if it did not.
            Uncertain(format!(
                "{name} was stored but the compile did not reach IRIS: {e}"
            ))
        }
    })?;
    if !resp.status().is_success() {
        return Err(Uncertain(format!(
            "{name} was stored but its compile answered HTTP {}",
            resp.status()
        )));
    }
    // An answer that is not JSON has not said the class compiled. `unwrap_or_default()` here would
    // turn it into `null`, which has no errors in it, which reads as a clean compile.
    let body: serde_json::Value = resp.json().await.map_err(|e| {
        Uncertain(format!(
            "{name} was stored but the compile's answer was not JSON ({e}), so whether it \
             compiled is unknown"
        ))
    })?;
    let console: Vec<String> = body["console"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let errors = crate::tools::compile_error_list(&body, &console);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(DoesNotCompile(format!(
            "{name} was stored but does not compile: {}",
            errors.join("; ")
        )))
    }
}

/// What the class step amounted to, for the envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassOutcome {
    /// The XData now has the change and the class compiled.
    Saved,
    /// The XData already agreed with the configuration; nothing was written.
    AlreadyInStep(String),
    /// The configuration changed and the class did not. Carries why.
    NotSaved(String),
    /// #596: the edited class did not compile, so the text read before the edit was written back
    /// and compiled. That compile replays the XData into the configuration, so the configuration is
    /// back too (measured on 2026.1: a configuration the failed compile had left unopenable was the
    /// pre-edit one again). Nothing the action did remains. Carries the compile errors.
    RolledBack(String),
    /// #596: the edited class did not compile, AND writing the previous text back failed. The
    /// class holds text that does not compile, so the production cannot be opened.
    NotRestored {
        why: String,
        restore: String,
        previous_text: String,
    },
}

impl ClassOutcome {
    /// The reason for `attach_class_save`: `None` means the class matches the configuration.
    pub fn error(&self) -> Option<&str> {
        match self {
            ClassOutcome::Saved | ClassOutcome::AlreadyInStep(_) => None,
            ClassOutcome::NotSaved(r) | ClassOutcome::RolledBack(r) => Some(r),
            ClassOutcome::NotRestored { why, .. } => Some(why),
        }
    }
}

/// Apply a plan that was computed from the class text.
///
/// `original` is the class text the plan was computed from. #596: when the edit stores and does not
/// compile, that text is written back, which also puts the configuration back.
pub async fn apply_plan(
    iris: &IrisConnection,
    client: &reqwest::Client,
    production: &str,
    namespace: &str,
    plan: XDataEdit,
    original: &str,
) -> ClassOutcome {
    match plan {
        XDataEdit::NoChange(why) => ClassOutcome::AlreadyInStep(why),
        XDataEdit::Conflict(why) => ClassOutcome::NotSaved(why),
        XDataEdit::Edited(text) => {
            match write_class_text(iris, client, production, namespace, &text).await {
                Ok(()) => ClassOutcome::Saved,
                Err(ClassWriteError::DoesNotCompile(why)) => {
                    match write_class_text(iris, client, production, namespace, original).await {
                        Ok(()) => ClassOutcome::RolledBack(why),
                        Err(restore) => ClassOutcome::NotRestored {
                            why,
                            restore: restore.reason().to_string(),
                            previous_text: original.to_string(),
                        },
                    }
                }
                Err(other) => ClassOutcome::NotSaved(other.reason().to_string()),
            }
        }
    }
}
