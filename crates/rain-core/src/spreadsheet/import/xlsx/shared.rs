use super::super::xml::{XmlEvent, XmlReader, decode_xlsx_escapes, string_text};
use super::super::{ImportError, MAX_IMPORT_TEXT_BYTES};

const MAX_SHARED_STRINGS: usize = 2_000_000;
const MAX_XML_EVENTS: usize = 100_000_000;

#[derive(Clone, Debug)]
pub(crate) struct SharedString {
    pub(crate) text: String,
    pub(crate) rich: bool,
}

pub(crate) fn read_shared_strings(bytes: &[u8]) -> Result<Vec<SharedString>, ImportError> {
    let mut reader = XmlReader::new(bytes, "xl/sharedStrings.xml", MAX_XML_EVENTS);
    let mut strings: Vec<SharedString> = Vec::new();
    let mut current_text = String::new();
    let mut current_rich = false;
    let mut in_si = false;
    let mut skip_phonetic = 0usize;
    let mut preserve_stack: Vec<bool> = vec![false];
    let mut t_state: Option<(bool, usize)> = None;
    let mut total_bytes = 0usize;

    loop {
        match reader.next_event()? {
            XmlEvent::Start(start) => {
                let inherited = *preserve_stack.last().unwrap_or(&false);
                let preserve = match start.attr_xml("space") {
                    Some("preserve") => true,
                    Some("default") => false,
                    Some(_) => inherited,
                    None => inherited,
                };
                preserve_stack.push(preserve);
                match start.name.as_str() {
                    "si" => {
                        if in_si {
                            return Err(ImportError::new(
                                "xl/sharedStrings.xml: nested <si> element",
                            ));
                        }
                        in_si = true;
                        current_text.clear();
                        current_rich = false;
                    }
                    "rPh" => skip_phonetic += 1,
                    "r" | "rPr" if in_si && skip_phonetic == 0 => current_rich = true,
                    "t" => t_state = Some((preserve, current_text.len())),
                    _ => {}
                }
            }
            XmlEvent::Empty(start) => match start.name.as_str() {
                "r" | "rPr" if in_si && skip_phonetic == 0 => current_rich = true,
                "si" => {
                    if strings.len() >= MAX_SHARED_STRINGS {
                        return Err(ImportError::new(
                            "xl/sharedStrings.xml has too many strings",
                        ));
                    }
                    strings.push(SharedString {
                        text: String::new(),
                        rich: false,
                    });
                }
                _ => {}
            },
            XmlEvent::End(name) => {
                if name == "t"
                    && let Some((preserve, start_len)) = t_state.take()
                {
                    let kept = string_text(&current_text[start_len..], preserve).to_owned();
                    current_text.truncate(start_len);
                    current_text.push_str(&kept);
                } else if name == "rPh" {
                    skip_phonetic = skip_phonetic.saturating_sub(1);
                } else if name == "si" && in_si {
                    let decoded = decode_xlsx_escapes(&current_text);
                    total_bytes = total_bytes.saturating_add(decoded.len());
                    if total_bytes > MAX_IMPORT_TEXT_BYTES {
                        return Err(ImportError::new(
                            "shared strings exceed the import memory limit",
                        ));
                    }
                    if strings.len() >= MAX_SHARED_STRINGS {
                        return Err(ImportError::new(
                            "xl/sharedStrings.xml has too many strings",
                        ));
                    }
                    strings.push(SharedString {
                        text: decoded,
                        rich: current_rich,
                    });
                    current_text.clear();
                    current_rich = false;
                    in_si = false;
                }
                preserve_stack.pop();
            }
            XmlEvent::Text(text) | XmlEvent::CData(text) => {
                if let Some((_, _)) = t_state
                    && in_si
                    && skip_phonetic == 0
                {
                    current_text.push_str(&text);
                }
            }
            XmlEvent::Eof => break,
        }
    }
    Ok(strings)
}
