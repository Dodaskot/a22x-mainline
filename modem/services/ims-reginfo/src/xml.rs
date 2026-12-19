//! Small, namespace-aware XML reader for in-memory UTF-8 input.
//!
//! The caller bounds its input and commits observations **only** on success.
//! Parsing is iterative, with no DTDs, entity declarations, or resource loading.
//! Events borrow from the input or temporary, normalized XML values.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const XML: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS: &str = "http://www.w3.org/2000/xmlns/";

/// Invalid or unsupported XML. The error deliberately contains no peer data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct XmlError;

impl std::fmt::Display for XmlError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("invalid or unsupported XML")
    }
}

impl std::error::Error for XmlError {}

type Result<T> = std::result::Result<T, XmlError>;
type Attr<'a> = (&'a str, Cow<'a, str>);

/// A start tag. Attribute values and text have XML references expanded.
pub struct Element<'a> {
    /// Zero for the document element.
    pub depth: usize,
    pub namespace: Option<&'a str>,
    /// Local name without the namespace prefix.
    pub name: &'a str,
    attrs: &'a [Attr<'a>],
}

impl Element<'_> {
    /// Number of ordinary attributes, including qualified attributes.
    /// Namespace declarations are excluded, as in ElementTree's attrib map.
    pub fn attribute_count(&self) -> usize {
        self.attrs
            .iter()
            .filter(|(name, _)| *name != "xmlns" && !name.starts_with("xmlns:"))
            .count()
    }

    /// Return an unqualified attribute. Default namespaces never apply here.
    pub fn attr(&self, name: &str) -> Option<&str> {
        if name == "xmlns" || name.contains(':') {
            return None;
        }
        self.attrs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, v)| v.as_ref())
    }
}

/// Empty elements emit both Start and End. Text, including CDATA, may arrive
/// in several fragments. Comments and processing instructions do not emit data.
pub enum Event<'a> {
    Start(Element<'a>),
    End { depth: usize },
    Text(&'a str),
}

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(XmlError)
}

fn valid_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

fn space(c: char) -> bool {
    matches!(c, ' ' | '\n' | '\t' | '\r')
}

// XML 1.0 NameStartChar and NameChar, excluding the QName separator.
fn name_start(c: char) -> bool {
    matches!(c, 'A'..='Z' | '_' | 'a'..='z' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}'
        | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}'
        | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}'
        | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}'
        | '\u{10000}'..='\u{effff}')
}

fn name_char(c: char) -> bool {
    name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}

fn reference(token: &str) -> Result<char> {
    match token {
        "amp" => Ok('&'),
        "lt" => Ok('<'),
        "gt" => Ok('>'),
        "apos" => Ok('\''),
        "quot" => Ok('"'),
        _ => {
            let digits = token.strip_prefix('#').ok_or(XmlError)?;
            let (radix, digits) = digits.strip_prefix('x').map_or((10, digits), |v| (16, v));
            require(digits.as_bytes().first() != Some(&b'+'))?;
            u32::from_str_radix(digits, radix)
                .ok()
                .and_then(char::from_u32)
                .filter(|c| valid_char(*c))
                .ok_or(XmlError)
        }
    }
}

fn decode(mut value: &str, attribute: bool) -> Result<Cow<'_, str>> {
    let special = |c| c == '&' || (attribute && matches!(c, '\n' | '\t'));
    if !value.contains(special) {
        return Ok(Cow::Borrowed(value));
    }
    let mut result = String::with_capacity(value.len());
    while let Some(i) = value.find(special) {
        result.push_str(&value[..i]);
        if value.as_bytes()[i] == b'&' {
            let (token, rest) = value[i + 1..].split_once(';').ok_or(XmlError)?;
            result.push(reference(token)?);
            value = rest;
        } else {
            result.push(' ');
            value = &value[i + 1..];
        }
    }
    result.push_str(value);
    Ok(Cow::Owned(result))
}

struct Cursor<'a>(&'a str);

impl<'a> Cursor<'a> {
    fn take(&mut self, prefix: &str) -> bool {
        if let Some(tail) = self.0.strip_prefix(prefix) {
            self.0 = tail;
            true
        } else {
            false
        }
    }

    fn skip_space(&mut self) -> bool {
        let start = self.0.len();
        self.0 = self.0.trim_start_matches(space);
        start != self.0.len()
    }

    fn until(&mut self, marker: &str) -> Result<&'a str> {
        let (body, rest) = self.0.split_once(marker).ok_or(XmlError)?;
        self.0 = rest;
        Ok(body)
    }

    fn local_name(&mut self) -> Result<()> {
        require(self.0.starts_with(name_start))?;
        self.0 = self.0.trim_start_matches(name_char);
        Ok(())
    }

    fn qname(&mut self) -> Result<&'a str> {
        let start = self.0;
        self.local_name()?;
        if self.take(":") {
            self.local_name()?;
        }
        Ok(&start[..start.len() - self.0.len()])
    }

    fn value(&mut self) -> Result<&'a str> {
        self.skip_space();
        require(self.take("="))?;
        self.skip_space();
        let marker = if self.take("'") {
            "'"
        } else {
            require(self.take("\""))?;
            "\""
        };
        let raw = self.until(marker)?;
        require(!raw.contains('<'))?;
        Ok(raw)
    }

    fn declaration(&mut self) -> Result<()> {
        if !self
            .0
            .strip_prefix("<?xml")
            .is_some_and(|tail| tail.starts_with(space))
        {
            return Ok(());
        }
        self.0 = &self.0[5..];
        self.skip_space();
        require(self.take("version"))?;
        let minor = self.value()?.strip_prefix("1.").ok_or(XmlError)?;
        require(!minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()))?;
        if self.skip_space() {
            if self.take("encoding") {
                // Already decoded as UTF-8 by the caller, like ElementTree
                // parsing Unicode input. Only validate the declaration syntax.
                let encoding = self.value()?;
                require(
                    encoding.starts_with(|c: char| c.is_ascii_alphabetic())
                        && encoding
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
                )?;
                if !self.skip_space() {
                    return require(self.take("?>"));
                }
            }
            if self.take("standalone") {
                require(matches!(self.value()?, "yes" | "no"))?;
                self.skip_space();
            }
        }
        require(self.take("?>"))
    }

    fn attributes(&mut self, attrs: &mut Vec<Attr<'a>>) -> Result<bool> {
        attrs.clear();
        loop {
            let separated = self.skip_space();
            if self.take(">") {
                return Ok(false);
            }
            if self.take("/>") {
                return Ok(true);
            }
            require(separated)?;
            let key = self.qname()?;
            attrs.push((key, decode(self.value()?, true)?));
        }
    }
}

// Intern namespace URIs once per document. Repeated qualified names use dense
// IDs, so a long URI is never copied or hashed once per referring element.
#[derive(Default)]
struct Namespaces<'a> {
    uris: Vec<Rc<str>>,
    ids: HashMap<Rc<str>, usize>,
    scopes: HashMap<&'a str, Vec<usize>>,
    changes: Vec<&'a str>,
    seen: HashSet<(usize, &'a str)>,
}

impl<'a> Namespaces<'a> {
    fn declare(&mut self, prefix: &'a str, uri: &str) -> Result<()> {
        require(prefix != "xmlns" && uri != XMLNS && !uri.contains('}'))?;
        require((prefix == "xml") == (uri == XML))?;
        require(prefix.is_empty() || !uri.is_empty())?;
        let id = if let Some(id) = self.ids.get(uri) {
            *id
        } else {
            let uri = Rc::<str>::from(uri);
            let id = self.uris.len();
            self.uris.push(uri.clone());
            self.ids.insert(uri, id);
            id
        };
        self.scopes.entry(prefix).or_default().push(id);
        self.changes.push(prefix);
        Ok(())
    }

    fn resolve(&self, name: &'a str, attribute: bool) -> Result<(usize, &'a str)> {
        let (prefix, local) = name.split_once(':').unwrap_or(("", name));
        if attribute && prefix.is_empty() {
            return Ok((0, local));
        }
        let id = self
            .scopes
            .get(prefix)
            .and_then(|ids| ids.last())
            .ok_or(XmlError)?;
        Ok((*id, local))
    }

    fn enter(&mut self, attrs: &[Attr<'a>]) -> Result<()> {
        self.seen.clear();
        for (name, value) in attrs {
            if let Some(prefix) = name
                .strip_prefix("xmlns:")
                .or_else(|| (*name == "xmlns").then_some(""))
            {
                require(self.seen.insert((usize::MAX, prefix)))?;
                self.declare(prefix, value)?;
            }
        }
        for (name, _) in attrs {
            if *name != "xmlns" && !name.starts_with("xmlns:") {
                let key = self.resolve(name, true)?;
                require(self.seen.insert(key))?;
            }
        }
        Ok(())
    }

    fn leave(&mut self, mark: usize) {
        for prefix in self.changes.drain(mark..) {
            if let Some(ids) = self.scopes.get_mut(prefix) {
                ids.pop();
            }
        }
    }
}

/// Validate one XML document. A malformed suffix can invalidate earlier
/// callbacks, so the visitor must only stage data until this returns Ok.
pub fn parse(input: &str, mut visitor: impl FnMut(Event<'_>)) -> Result<()> {
    require(input.chars().all(valid_char))?;
    let normalized;
    let input = if input.contains('\r') {
        normalized = input.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        input
    };
    let mut cursor = Cursor(input.strip_prefix('\u{feff}').unwrap_or(input));
    cursor.declaration()?;
    let mut ns = Namespaces::default();
    ns.declare("", "")?;
    ns.declare("xml", XML)?;
    let mut stack = Vec::new();
    let mut attrs = Vec::new();
    let mut root = false;
    while !cursor.0.is_empty() {
        let depth = stack.len();
        if cursor.take("<!--") {
            let comment = cursor.until("-->")?;
            require(!comment.contains("--") && !comment.ends_with('-'))?;
        } else if cursor.take("<?") {
            let target = cursor.qname()?;
            require(!target.contains(':') && !target.eq_ignore_ascii_case("xml"))?;
            require(cursor.0.starts_with("?>") || cursor.skip_space())?;
            cursor.until("?>")?;
        } else if cursor.take("<![CDATA[") {
            require(depth > 0)?;
            visitor(Event::Text(cursor.until("]]>")?));
        } else if cursor.take("</") {
            let (name, mark) = stack.pop().ok_or(XmlError)?;
            require(cursor.qname()? == name)?;
            cursor.skip_space();
            require(cursor.take(">"))?;
            ns.leave(mark);
            visitor(Event::End { depth: stack.len() });
        } else if cursor.take("<") {
            require(depth > 0 || !root)?;
            root = true;
            let name = cursor.qname()?;
            let empty = cursor.attributes(&mut attrs)?;
            let mark = ns.changes.len();
            ns.enter(&attrs)?;
            let (id, local) = ns.resolve(name, false)?;
            visitor(Event::Start(Element {
                depth,
                namespace: (id != 0).then(|| ns.uris[id].as_ref()),
                name: local,
                attrs: &attrs,
            }));
            if empty {
                ns.leave(mark);
                visitor(Event::End { depth });
            } else {
                stack.push((name, mark));
            }
        } else if depth > 0 {
            let end = cursor.0.find('<').ok_or(XmlError)?;
            let text = &cursor.0[..end];
            require(!text.contains("]]>"))?;
            visitor(Event::Text(&decode(text, false)?));
            cursor.0 = &cursor.0[end..];
        } else {
            require(cursor.skip_space())?;
        }
    }
    require(root && stack.is_empty())
}
