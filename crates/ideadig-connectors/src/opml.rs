use crate::error::ConnectorError;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpmlFeed {
    pub title: String,
    pub xml_url: String,
    pub html_url: Option<String>,
    pub category: Option<String>,
}

struct OutlineAttrs {
    title: Option<String>,
    text: Option<String>,
    xml_url: Option<String>,
    html_url: Option<String>,
    category: Option<String>,
}

fn read_outline_attrs(e: &BytesStart<'_>) -> Result<OutlineAttrs, ConnectorError> {
    let mut attrs = OutlineAttrs {
        title: None,
        text: None,
        xml_url: None,
        html_url: None,
        category: None,
    };

    for attr in e.attributes() {
        let attr = attr.map_err(|err| ConnectorError::OpmlParse(err.to_string()))?;
        let val = attr
            .unescape_value()
            .map_err(|err| ConnectorError::OpmlParse(err.to_string()))?
            .trim()
            .to_string();
        let key = attr.key.as_ref();
        if key.eq_ignore_ascii_case(b"xmlUrl") {
            attrs.xml_url = Some(val);
            continue;
        }
        if val.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case(b"htmlUrl") {
            attrs.html_url = Some(val);
        } else if key.eq_ignore_ascii_case(b"title") {
            attrs.title = Some(val);
        } else if key.eq_ignore_ascii_case(b"text") {
            attrs.text = Some(val);
        } else if key.eq_ignore_ascii_case(b"category") {
            attrs.category = Some(val);
        }
    }

    Ok(attrs)
}

pub fn parse_opml(xml: &str) -> Result<Vec<OpmlFeed>, ConnectorError> {
    if xml.trim().is_empty() {
        return Err(ConnectorError::OpmlParse("empty OPML input".to_string()));
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut feeds = Vec::new();
    let mut category_stack: Vec<Option<String>> = Vec::new();
    let mut depth: usize = 0;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                depth += 1;
                if e.name().as_ref().eq_ignore_ascii_case(b"outline") {
                    let attrs = read_outline_attrs(e)?;
                    if let Some(xml_url) = attrs.xml_url {
                        let inherited_cat = category_stack
                            .iter()
                            .rev()
                            .find_map(|c| c.clone());
                        let title = attrs
                            .title
                            .or(attrs.text)
                            .unwrap_or_else(|| xml_url.clone());
                        feeds.push(OpmlFeed {
                            title,
                            xml_url,
                            html_url: attrs.html_url,
                            category: attrs.category.or(inherited_cat),
                        });
                        category_stack.push(None);
                    } else {
                        category_stack.push(attrs.title.or(attrs.text));
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if e.name().as_ref().eq_ignore_ascii_case(b"outline") {
                    let attrs = read_outline_attrs(e)?;
                    if let Some(xml_url) = attrs.xml_url {
                        let inherited_cat = category_stack
                            .iter()
                            .rev()
                            .find_map(|c| c.clone());
                        let title = attrs
                            .title
                            .or(attrs.text)
                            .unwrap_or_else(|| xml_url.clone());
                        feeds.push(OpmlFeed {
                            title,
                            xml_url,
                            html_url: attrs.html_url,
                            category: attrs.category.or(inherited_cat),
                        });
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                depth = depth.checked_sub(1).ok_or_else(|| {
                    ConnectorError::OpmlParse("unexpected closing tag in OPML".to_string())
                })?;
                if e.name().as_ref().eq_ignore_ascii_case(b"outline") {
                    category_stack.pop();
                }
            }
            Ok(Event::Eof) => {
                if depth != 0 {
                    return Err(ConnectorError::OpmlParse(format!(
                        "truncated OPML: {depth} unclosed element(s) at EOF"
                    )));
                }
                break;
            }
            Err(err) => return Err(ConnectorError::OpmlParse(err.to_string())),
            _ => {}
        }
    }

    Ok(feeds)
}
