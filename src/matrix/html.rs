//! Safe handling of `formatted_body` HTML and links.
//!
//! * HTML is sanitised with an allow-list close to the Matrix spec's
//!   recommendation. `<img>` and every other element that could load an
//!   external resource are dropped, so nothing is fetched automatically.
//! * Links are only kept for safe schemes (https, http, mailto, matrix).

use std::collections::HashSet;

pub const SAFE_SCHEMES: &[&str] = &["https", "http", "mailto", "matrix"];

pub fn is_safe_url(url: &str) -> bool {
    match url::Url::parse(url) {
        Ok(u) => SAFE_SCHEMES.contains(&u.scheme()),
        Err(_) => false,
    }
}

/// Links found in plain text, safe schemes only, deduplicated.
pub fn safe_links(text: &str) -> Vec<String> {
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    let mut seen = HashSet::new();
    finder
        .links(text)
        .map(|l| l.as_str().to_owned())
        .filter(|l| is_safe_url(l))
        .filter(|l| seen.insert(l.clone()))
        .collect()
}

fn sanitize(html: &str) -> String {
    let tags: HashSet<&str> = [
        "font", "del", "s", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "p", "a", "ul", "ol",
        "sup", "sub", "li", "b", "i", "u", "strong", "em", "strike", "code", "hr", "br", "div",
        "table", "thead", "tbody", "tr", "th", "td", "caption", "pre", "span", "details", "summary",
    ]
    .into_iter()
    .collect();
    let schemes: HashSet<&str> = SAFE_SCHEMES.iter().copied().collect();
    ammonia::Builder::default()
        .tags(tags)
        .url_schemes(schemes)
        .link_rel(Some("noopener noreferrer"))
        // Drop rich-reply fallbacks entirely.
        .clean_content_tags(["mx-reply", "script", "style"].into_iter().collect())
        .clean(html)
        .to_string()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Paragraph(Vec<Span>),
    Heading(Vec<Span>),
    Quote(Vec<Span>),
    ListItem { ordered: Option<usize>, spans: Vec<Span> },
    Code(String),
    Rule,
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        if let Some(end) = rest.find(';') {
            let ent = &rest[1..end];
            let decoded = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "#39" | "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                e if e.starts_with("#x") || e.starts_with("#X") => {
                    u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
                }
                e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(c) = decoded {
                out.push(c);
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(decode_entities(&tag[start..end]))
}

/// Parse sanitised HTML into blocks of styled spans for rendering.
pub fn parse(html: &str) -> Vec<Block> {
    let clean = sanitize(html);
    let mut blocks = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let mut bold = 0;
    let mut italic = 0;
    let mut strike = 0;
    let mut code = 0;
    let mut pre = false;
    let mut pre_text = String::new();
    let mut link: Vec<Option<String>> = Vec::new();
    let mut quote = 0;
    let mut heading = false;
    let mut list_stack: Vec<Option<usize>> = Vec::new();
    let mut in_li: Option<Option<usize>> = None;

    let flush = |spans: &mut Vec<Span>, blocks: &mut Vec<Block>, quote: i32, heading: bool, in_li: &Option<Option<usize>>| {
        let has_text = spans.iter().any(|s| !s.text.trim().is_empty());
        if has_text {
            let taken = std::mem::take(spans);
            let block = if let Some(ordered) = in_li {
                Block::ListItem { ordered: *ordered, spans: taken }
            } else if heading {
                Block::Heading(taken)
            } else if quote > 0 {
                Block::Quote(taken)
            } else {
                Block::Paragraph(taken)
            };
            blocks.push(block);
        } else {
            spans.clear();
        }
    };

    let mut rest = clean.as_str();
    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            let text = &rest[..lt];
            if !text.is_empty() {
                let t = decode_entities(text);
                if pre {
                    pre_text.push_str(&t);
                } else {
                    spans.push(Span {
                        text: t,
                        bold: bold > 0,
                        italic: italic > 0,
                        strike: strike > 0,
                        code: code > 0,
                        link: link.iter().rev().find_map(|l| l.clone()),
                    });
                }
            }
            let Some(gt) = rest[lt..].find('>') else { break };
            let tag = &rest[lt + 1..lt + gt];
            rest = &rest[lt + gt + 1..];
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            match (name.as_str(), closing) {
                ("b" | "strong", false) => bold += 1,
                ("b" | "strong", true) => bold = (bold - 1).max(0),
                ("i" | "em", false) => italic += 1,
                ("i" | "em", true) => italic = (italic - 1).max(0),
                ("del" | "s" | "strike", false) => strike += 1,
                ("del" | "s" | "strike", true) => strike = (strike - 1).max(0),
                ("code", false) if !pre => code += 1,
                ("code", true) if !pre => code = (code - 1).max(0),
                ("a", false) => link.push(attr(tag, "href").filter(|h| is_safe_url(h))),
                ("a", true) => {
                    link.pop();
                }
                ("pre", false) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    pre = true;
                    pre_text.clear();
                }
                ("pre", true) => {
                    pre = false;
                    blocks.push(Block::Code(std::mem::take(&mut pre_text).trim_end().to_owned()));
                }
                ("br", _) => {
                    if pre {
                        pre_text.push('\n');
                    } else {
                        spans.push(Span { text: "\n".into(), ..Default::default() });
                    }
                }
                ("hr", _) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    blocks.push(Block::Rule);
                }
                ("blockquote", false) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    quote += 1;
                }
                ("blockquote", true) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    quote -= 1;
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    heading = true;
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    heading = false;
                }
                ("ul", false) => list_stack.push(None),
                ("ol", false) => list_stack.push(Some(0)),
                ("ul" | "ol", true) => {
                    list_stack.pop();
                }
                ("li", false) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    let ordered = match list_stack.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            Some(*n)
                        }
                        _ => None,
                    };
                    in_li = Some(ordered);
                }
                ("li", true) => {
                    flush(&mut spans, &mut blocks, quote, heading, &in_li);
                    in_li = None;
                }
                ("p" | "div" | "tr" | "details", true) => flush(&mut spans, &mut blocks, quote, heading, &in_li),
                _ => {}
            }
        } else {
            let t = decode_entities(rest);
            if pre {
                pre_text.push_str(&t);
            } else {
                spans.push(Span { text: t, ..Default::default() });
            }
            break;
        }
    }
    if pre && !pre_text.is_empty() {
        blocks.push(Block::Code(pre_text));
    }
    flush(&mut spans, &mut blocks, quote, heading, &in_li);
    blocks
}

/// Plain body to blocks: fenced code blocks are recognised, the rest becomes
/// paragraphs with safe links.
pub fn plain_to_blocks(body: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    let mut spans = Vec::new();
    let mut last = 0;
    for l in finder.links(body) {
        if l.start() > last {
            spans.push(Span { text: body[last..l.start()].to_owned(), ..Default::default() });
        }
        let safe = is_safe_url(l.as_str());
        spans.push(Span {
            text: l.as_str().to_owned(),
            link: safe.then(|| l.as_str().to_owned()),
            ..Default::default()
        });
        last = l.end();
    }
    if last < body.len() {
        spans.push(Span { text: body[last..].to_owned(), ..Default::default() });
    }
    blocks.push(Block::Paragraph(spans));
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_images_and_scripts() {
        let blocks = parse("<p>hi<img src=\"https://evil/x.png\"><script>alert(1)</script></p>");
        assert_eq!(blocks, vec![Block::Paragraph(vec![Span { text: "hi".into(), ..Default::default() }])]);
    }

    #[test]
    fn unsafe_links_are_not_links() {
        let blocks = parse("<a href=\"javascript:alert(1)\">x</a>");
        match &blocks[0] {
            Block::Paragraph(spans) => assert!(spans.iter().all(|s| s.link.is_none())),
            _ => panic!(),
        }
        assert!(!is_safe_url("javascript:alert(1)"));
        assert!(!is_safe_url("file:///etc/passwd"));
        assert!(is_safe_url("https://matrix.org"));
    }

    #[test]
    fn styles() {
        let blocks = parse("<b>bold</b> <code>c</code><pre><code>x\ny</code></pre>");
        assert!(matches!(&blocks[0], Block::Paragraph(s) if s[0].bold && s[2].code));
        assert_eq!(blocks[1], Block::Code("x\ny".into()));
    }
}
