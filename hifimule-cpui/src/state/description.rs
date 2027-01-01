//! The descriptions of podcasts, which come from anywhere as plain text or as HTML. Only words,
//! simple emphasis, lists and web links are kept.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Block {
    pub spans: Vec<Span>,
}

/// Elements whose content is not for reading.
const DISCARDED: [&str; 8] = [
    "script", "style", "iframe", "object", "embed", "svg", "math", "form",
];
/// Any of these says that the text is HTML.
const KNOWN: [&str; 24] = [
    "p",
    "br",
    "strong",
    "b",
    "em",
    "i",
    "ul",
    "ol",
    "li",
    "a",
    "div",
    "span",
    "h1",
    "h2",
    "h3",
    "h4",
    "blockquote",
    "script",
    "style",
    "iframe",
    "hr",
    "img",
    "u",
    "pre",
];

#[derive(Default)]
struct Reader {
    blocks: Vec<Block>,
    block: Block,
    bold: u32,
    italic: u32,
    link: Option<String>,
    /// The number of the next entry of each open list; `None` in one without numbers.
    lists: Vec<Option<u32>>,
}

struct Tag<'a> {
    name: String,
    closing: bool,
    attributes: &'a str,
}

enum Markup<'a> {
    Tag(Tag<'a>, usize),
    /// A comment or the like, of this length.
    Hidden(usize),
    /// It never ends. Whoever reads must stop here, or would look for the end again and again.
    Unfinished,
    /// A bracket like any other character.
    Text,
}

/// What the bracket at the start of `text` begins, as a browser would see it.
fn markup(text: &str) -> Markup<'_> {
    let up_to = |end: &str| match text.find(end) {
        Some(at) => Markup::Hidden(at + end.len()),
        None => Markup::Unfinished,
    };
    let rest = &text[1..];
    if rest.starts_with("!--") {
        return up_to("-->");
    }
    let closing = rest.starts_with('/');
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        let hidden = closing || rest.starts_with(['!', '?']);
        return if hidden { up_to(">") } else { Markup::Text };
    }
    let Some(length) = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/') else {
        return Markup::Unfinished;
    };
    let (name, attributes) = rest.split_at(length);
    // Only a quote after an equals sign can hold a closing bracket.
    let (mut quote, mut last) = (None, ' ');
    let end = attributes.find(|c: char| {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if (c == '"' || c == '\'') && last == '=' => quote = Some(c),
            None if c == '>' => return true,
            None => {}
        }
        if !c.is_whitespace() {
            last = c;
        }
        false
    });
    let Some(end) = end else {
        return Markup::Unfinished;
    };
    let tag = Tag {
        name: name.to_ascii_lowercase(),
        closing,
        attributes: &attributes[..end],
    };
    Markup::Tag(tag, text.len() - attributes.len() + end + 1)
}

fn attribute(attributes: &str, wanted: &str) -> Option<String> {
    let mut rest = attributes;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if rest.is_empty() {
            return None;
        }
        let length = rest.find(|c: char| c == '=' || c.is_whitespace());
        let (name, after) = rest.split_at(length.unwrap_or(rest.len()));
        let after = after.trim_start();
        let Some(value) = after.strip_prefix('=') else {
            rest = after;
            continue;
        };
        let value = value.trim_start();
        let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'');
        let (value, after) = match quote {
            Some(quote) => value[1..].split_once(quote)?,
            None => value.split_at(value.find(char::is_whitespace).unwrap_or(value.len())),
        };
        if name.eq_ignore_ascii_case(wanted) {
            return Some(decode(value));
        }
        rest = after;
    }
}

fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let hex = number.strip_prefix(['x', 'X']);
        let code = hex.map_or_else(|| number.parse(), |hex| u32::from_str_radix(hex, 16));
        return char::from_u32(code.ok()?).filter(|c| !c.is_control() || c.is_whitespace());
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "bull" => '•',
        "copy" => '©',
        "eacute" => 'é',
        "egrave" => 'è',
        "agrave" => 'à',
        "ccedil" => 'ç',
        _ => return None,
    })
}

fn decode(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        decoded.push_str(&rest[..at]);
        rest = &rest[at..];
        // No entity known here is longer.
        let end = rest.bytes().take(12).position(|byte| byte == b';');
        let known = end.and_then(|end| Some((entity(&rest[1..end])?, end + 1)));
        let (character, length) = known.unwrap_or(('&', 1));
        decoded.push(character);
        rest = &rest[length..];
    }
    decoded + rest
}

fn web_link(address: &str) -> Option<String> {
    let address = address.trim();
    let scheme = address.split_once("://")?.0.to_ascii_lowercase();
    let safe = !address.contains(|c: char| c.is_whitespace() || c.is_control());
    (safe && (scheme == "http" || scheme == "https")).then(|| address.to_owned())
}

impl Reader {
    fn text(&mut self, text: &str) {
        let mut words = String::new();
        for character in decode(text).chars() {
            // As in a browser, line breaks and repeated spaces are one space.
            let space = matches!(character, ' ' | '\n' | '\r' | '\t');
            let last = words.chars().next_back().or_else(|| {
                let span = self.block.spans.last()?;
                span.text.chars().next_back()
            });
            if !space {
                words.push(character);
            } else if last.is_some_and(|last| last != ' ' && last != '\n') {
                words.push(' ');
            }
        }
        self.push(words);
    }

    fn push(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        let span = Span {
            text,
            bold: self.bold > 0,
            italic: self.italic > 0,
            link: self.link.clone(),
        };
        let last = self.block.spans.last_mut();
        match last.filter(|last| {
            (last.bold, last.italic, &last.link) == (span.bold, span.italic, &span.link)
        }) {
            Some(last) => last.text.push_str(&span.text),
            None => self.block.spans.push(span),
        }
    }

    fn end_block(&mut self) {
        let mut block = std::mem::take(&mut self.block);
        if let Some(last) = block.spans.last_mut() {
            last.text.truncate(last.text.trim_end_matches(' ').len());
        }
        block.spans.retain(|span| !span.text.is_empty());
        if !block.spans.is_empty() {
            self.blocks.push(block);
        }
    }

    fn tag(&mut self, tag: &Tag<'_>) {
        let count = |depth: u32| {
            if tag.closing {
                depth.saturating_sub(1)
            } else {
                depth + 1
            }
        };
        match &*tag.name {
            "b" | "strong" => self.bold = count(self.bold),
            "i" | "em" => self.italic = count(self.italic),
            "a" if tag.closing => self.link = None,
            "a" => {
                let address = attribute(tag.attributes, "href");
                self.link = address.and_then(|address| web_link(&address));
            }
            "ul" | "ol" => {
                self.end_block();
                if tag.closing {
                    self.lists.pop();
                } else {
                    self.lists.push((tag.name == "ol").then_some(1));
                }
            }
            "li" => {
                self.end_block();
                if !tag.closing {
                    let mark = match self.lists.last_mut() {
                        Some(Some(number)) => {
                            *number += 1;
                            format!("{}. ", *number - 1)
                        }
                        _ => "• ".to_owned(),
                    };
                    self.push(mark);
                }
            }
            "p" | "br" | "div" | "h1" | "h2" | "h3" | "h4" | "blockquote" | "hr" | "pre" => {
                self.end_block();
            }
            _ => {}
        }
    }
}

/// Where the element `name`, whose content starts at `from`, has ended.
fn after_element(source: &str, from: usize, name: &str) -> usize {
    let mut at = from;
    while let Some(next) = source[at..].find("</") {
        at += next;
        let (found, after) = (at + 2, at + 2 + name.len());
        let bytes = source.as_bytes();
        let same = bytes.get(found..after);
        if same.is_some_and(|same| same.eq_ignore_ascii_case(name.as_bytes()))
            && matches!(
                bytes.get(after),
                Some(b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/')
            )
        {
            return match markup(&source[at..]) {
                Markup::Tag(_, length) => at + length,
                _ => source.len(),
            };
        }
        at += 2;
    }
    source.len()
}

fn is_html(source: &str) -> bool {
    let mut at = 0;
    while let Some(next) = source[at..].find('<') {
        at += next;
        at += match markup(&source[at..]) {
            Markup::Tag(tag, _) if KNOWN.contains(&&*tag.name) => return true,
            Markup::Tag(_, length) | Markup::Hidden(length) => length,
            Markup::Unfinished => return false,
            Markup::Text => 1,
        };
    }
    false
}

pub fn describe(source: &str) -> Vec<Block> {
    let mut reader = Reader::default();
    if !is_html(source) {
        for line in source.lines() {
            reader.push(line.trim().to_owned());
            reader.end_block();
        }
        return reader.blocks;
    }
    let mut at = 0;
    while let Some(next) = source[at..].find('<') {
        reader.text(&source[at..at + next]);
        at += next;
        match markup(&source[at..]) {
            Markup::Tag(tag, length) => {
                at += length;
                if !DISCARDED.contains(&&*tag.name) {
                    reader.tag(&tag);
                } else if !tag.closing && !tag.attributes.ends_with('/') {
                    at = after_element(source, at, &tag.name);
                }
            }
            Markup::Hidden(length) => at += length,
            // Cut short: the rest is not for reading.
            Markup::Unfinished => at = source.len(),
            Markup::Text => {
                reader.text("<");
                at += 1;
            }
        }
    }
    reader.text(&source[at..]);
    reader.end_block();
    reader.blocks
}
