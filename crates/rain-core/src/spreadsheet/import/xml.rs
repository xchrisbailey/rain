//! Bounded XML reading for untrusted xlsx parts.
//!
//! No DTD or custom entity is ever expanded: a DOCTYPE is refused, predefined
//! entities and character references are resolved, and any other entity is an
//! error. Element nesting, event count and tree text are all bounded.

use quick_xml::XmlVersion;
use quick_xml::events::{BytesRef, BytesStart, Event};

use super::{ImportError, MAX_XML_DEPTH};

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XmlAttr {
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
    pub(crate) value: String,
}

#[derive(Clone, Debug)]
pub(crate) struct XmlStart {
    pub(crate) name: String,
    pub(crate) attrs: Vec<XmlAttr>,
}

impl XmlStart {
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.namespace.is_none() && a.name == name)
            .map(|a| a.value.as_str())
    }

    pub(crate) fn attr_ns(&self, namespace: &str, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.namespace.as_deref() == Some(namespace) && a.name == name)
            .map(|a| a.value.as_str())
    }

    pub(crate) fn attr_xml(&self, name: &str) -> Option<&str> {
        self.attr_ns(XML_NAMESPACE, name)
    }

    pub(crate) fn bool_attr(&self, name: &str, default: bool) -> bool {
        match self.attr(name).map(str::trim) {
            Some(v) if v == "1" || v.eq_ignore_ascii_case("true") => true,
            Some(v) if v == "0" || v.eq_ignore_ascii_case("false") => false,
            _ => default,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum XmlEvent {
    Start(XmlStart),
    Empty(XmlStart),
    End(String),
    Text(String),
    CData(String),
    Eof,
}

pub(crate) struct XmlReader<'a> {
    reader: quick_xml::Reader<&'a [u8]>,
    buffer: Vec<u8>,
    stack: Vec<String>,
    namespaces: Vec<(usize, String, String)>,
    events: usize,
    max_events: usize,
    context: String,
}

impl<'a> XmlReader<'a> {
    pub(crate) fn new(bytes: &'a [u8], context: impl Into<String>, max_events: usize) -> Self {
        let mut reader = quick_xml::Reader::from_reader(bytes);
        reader.config_mut().trim_text(false);
        Self {
            reader,
            buffer: Vec::new(),
            stack: Vec::new(),
            namespaces: Vec::new(),
            events: 0,
            max_events,
            context: context.into(),
        }
    }

    pub(crate) fn next_event(&mut self) -> Result<XmlEvent, ImportError> {
        let context = self.context.clone();
        let max_events = self.max_events;
        loop {
            self.buffer.clear();
            let event = match self.reader.read_event_into(&mut self.buffer) {
                Ok(event) => event,
                Err(error) => {
                    return Err(ImportError::new(format!("{context}: invalid XML: {error}")));
                }
            };
            self.events += 1;
            if self.events > max_events {
                return Err(ImportError::new(format!(
                    "{context}: XML part has too many events"
                )));
            }
            match event {
                Event::Start(start) => {
                    let depth = self.stack.len() + 1;
                    if depth > MAX_XML_DEPTH {
                        return Err(ImportError::new(format!(
                            "{context}: XML nesting is too deep"
                        )));
                    }
                    let opened = open_element(&mut self.namespaces, &start, depth, &context)?;
                    self.stack.push(opened.name.clone());
                    return Ok(XmlEvent::Start(opened));
                }
                Event::Empty(start) => {
                    let depth = self.stack.len() + 1;
                    let opened = open_element(&mut self.namespaces, &start, depth, &context)?;
                    while self.namespaces.last().is_some_and(|(d, _, _)| *d >= depth) {
                        self.namespaces.pop();
                    }
                    return Ok(XmlEvent::Empty(opened));
                }
                Event::End(end) => {
                    let name = end.local_name().as_ref().to_string();
                    let Some(top) = self.stack.pop() else {
                        return Err(ImportError::new(format!(
                            "{context}: unexpected closing element </{name}>"
                        )));
                    };
                    if top != name {
                        return Err(ImportError::new(format!(
                            "{context}: mismatched closing element </{name}> for <{top}>"
                        )));
                    }
                    let depth = self.stack.len() + 1;
                    while self.namespaces.last().is_some_and(|(d, _, _)| *d >= depth) {
                        self.namespaces.pop();
                    }
                    return Ok(XmlEvent::End(name));
                }
                Event::Text(text) => {
                    let content = text.xml_content(XmlVersion::Implicit1_0);
                    return Ok(XmlEvent::Text(content.into_owned()));
                }
                Event::CData(data) => {
                    let content = data.xml_content(XmlVersion::Implicit1_0);
                    return Ok(XmlEvent::CData(content.into_owned()));
                }
                Event::GeneralRef(reference) => {
                    let text = reference_of(&reference)
                        .map_err(|error| ImportError::new(format!("{context}: {error}")))?;
                    return Ok(XmlEvent::Text(text));
                }
                Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
                Event::DocType(_) => {
                    return Err(ImportError::new(format!(
                        "{context}: XML DOCTYPE declarations and entities are not allowed"
                    )));
                }
                Event::Eof => {
                    if !self.stack.is_empty() {
                        return Err(ImportError::new(format!(
                            "{context}: unclosed XML element <{}>",
                            self.stack.last().map(String::as_str).unwrap_or("")
                        )));
                    }
                    return Ok(XmlEvent::Eof);
                }
            }
        }
    }
}

fn open_element(
    namespaces: &mut Vec<(usize, String, String)>,
    element: &BytesStart<'_>,
    depth: usize,
    context: &str,
) -> Result<XmlStart, ImportError> {
    let name = element.local_name().as_ref().to_string();
    let mut raw = Vec::new();
    for attribute in element.attributes() {
        let attribute = attribute
            .map_err(|error| ImportError::new(format!("{context}: invalid attribute: {error}")))?;
        let key = attribute.key;
        let prefix = key.prefix();
        let local = key.local_name();
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| {
                ImportError::new(format!("{context}: invalid attribute value: {error}"))
            })?
            .into_owned();
        if prefix.is_none() && local.as_ref() == "xmlns" {
            namespaces.push((depth, String::new(), value));
        } else if prefix.is_some_and(|p| p.as_ref() == "xmlns") {
            namespaces.push((depth, local.as_ref().to_string(), value));
        } else {
            raw.push((attribute, value));
        }
    }
    let attrs = raw
        .into_iter()
        .map(|(attribute, value)| {
            let key = attribute.key;
            let namespace = match key.prefix() {
                None => None,
                Some(prefix) if prefix.as_ref() == "xml" => Some(XML_NAMESPACE.to_owned()),
                Some(prefix) => namespaces
                    .iter()
                    .rev()
                    .find(|(_, p, _)| p == prefix.as_ref())
                    .map(|(_, _, ns)| ns.clone()),
            };
            XmlAttr {
                name: key.local_name().as_ref().to_string(),
                namespace,
                value,
            }
        })
        .collect();
    Ok(XmlStart { name, attrs })
}

fn reference_of(reference: &BytesRef<'_>) -> Result<String, String> {
    if let Some(character) = reference
        .resolve_char_ref()
        .map_err(|e| format!("invalid character reference: {e}"))?
    {
        return Ok(character.to_string());
    }
    quick_xml::escape::resolve_predefined_entity(reference)
        .map(str::to_owned)
        .ok_or_else(|| format!("unknown entity: &{};", &**reference))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct XmlNode {
    pub(crate) name: String,
    pub(crate) attrs: Vec<XmlAttr>,
    pub(crate) text: String,
    pub(crate) has_text: bool,
    pub(crate) children: Vec<XmlNode>,
}

impl XmlNode {
    pub(crate) fn tag_name(&self) -> &str {
        &self.name
    }

    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.namespace.is_none() && a.name == name)
            .map(|a| a.value.as_str())
    }

    pub(crate) fn attr_rels_id(&self) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| {
                a.name == "id"
                    && a.namespace.as_deref().is_some_and(|ns| {
                        ns.ends_with("/relationships") || ns.ends_with("relationships")
                    })
            })
            .map(|a| a.value.as_str())
    }

    pub(crate) fn bool_attr(&self, name: &str, default: bool) -> bool {
        match self.attr(name).map(str::trim) {
            Some(v) if v == "1" || v.eq_ignore_ascii_case("true") => true,
            Some(v) if v == "0" || v.eq_ignore_ascii_case("false") => false,
            _ => default,
        }
    }

    pub(crate) fn text(&self) -> Option<&str> {
        if self.has_text {
            Some(&self.text)
        } else {
            None
        }
    }

    pub(crate) fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|n| n.name == name)
    }

    pub(crate) fn children_named<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = &'a XmlNode> + 'a {
        self.children.iter().filter(move |n| n.name == name)
    }

    pub(crate) fn children(&self) -> impl Iterator<Item = &XmlNode> {
        self.children.iter()
    }

    pub(crate) fn descendants(&self) -> Descendants<'_> {
        Descendants { stack: vec![self] }
    }
}

pub(crate) struct Descendants<'a> {
    stack: Vec<&'a XmlNode>,
}

impl<'a> Iterator for Descendants<'a> {
    type Item = &'a XmlNode;

    fn next(&mut self) -> Option<&'a XmlNode> {
        let node = self.stack.pop()?;
        self.stack.extend(node.children.iter().rev());
        Some(node)
    }
}

pub(crate) fn parse_tree(
    bytes: &[u8],
    context: &str,
    max_nodes: usize,
    max_text_bytes: usize,
) -> Result<XmlNode, ImportError> {
    let mut reader = XmlReader::new(bytes, context, max_nodes.saturating_mul(8).max(10_000));
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let mut nodes = 0usize;
    let mut text_bytes = 0usize;
    loop {
        match reader.next_event()? {
            XmlEvent::Start(start) => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err(ImportError::new(format!(
                        "{context}: XML part has too many elements"
                    )));
                }
                stack.push(XmlNode {
                    name: start.name,
                    attrs: start.attrs,
                    ..XmlNode::default()
                });
            }
            XmlEvent::Empty(start) => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err(ImportError::new(format!(
                        "{context}: XML part has too many elements"
                    )));
                }
                let node = XmlNode {
                    name: start.name,
                    attrs: start.attrs,
                    ..XmlNode::default()
                };
                attach(&mut stack, &mut root, node);
            }
            XmlEvent::End(_) => {
                let node = stack.pop().ok_or_else(|| {
                    ImportError::new(format!("{context}: unexpected closing element"))
                })?;
                attach(&mut stack, &mut root, node);
            }
            XmlEvent::Text(text) | XmlEvent::CData(text) => {
                text_bytes = text_bytes.saturating_add(text.len());
                if text_bytes > max_text_bytes {
                    return Err(ImportError::new(format!(
                        "{context}: XML text is too large"
                    )));
                }
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(&text);
                    node.has_text = true;
                }
            }
            XmlEvent::Eof => break,
        }
    }
    if !stack.is_empty() {
        return Err(ImportError::new(format!("{context}: unclosed XML element")));
    }
    root.ok_or_else(|| ImportError::new(format!("{context}: XML part is empty")))
}

fn attach(stack: &mut [XmlNode], root: &mut Option<XmlNode>, node: XmlNode) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else if root.is_none() {
        *root = Some(node);
    }
}

/// Trims XML whitespace from string text unless xml:space="preserve" is in force.
pub(crate) fn string_text(text: &str, preserve_space: bool) -> &str {
    if preserve_space {
        text
    } else {
        text.trim_matches([' ', '\t', '\n', '\r'])
    }
}

/// Decodes Excel's _xHHHH_ escapes for characters invalid in XML 1.0.
pub(crate) fn decode_xlsx_escapes(text: &str) -> String {
    if !text.contains("_x") {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if index + 6 < bytes.len()
            && bytes[index] == b'_'
            && bytes[index + 1] == b'x'
            && bytes[index + 6] == b'_'
            && bytes[index + 2..index + 6]
                .iter()
                .all(|b| b.is_ascii_hexdigit())
            && let Ok(code) = u32::from_str_radix(&text[index + 2..index + 6], 16)
            && let Some(c) = char::from_u32(code)
        {
            out.push(c);
            index += 7;
            continue;
        }
        let Some(c) = text[index..].chars().next() else {
            break;
        };
        out.push(c);
        index += c.len_utf8();
    }
    out
}
