//! Read CurseForge HTML without rendering it or fetching resources. MR supplies Markdown.
use super::Platform;
use htmlparser::{ElementEnd, Reference, Stream, Token, Tokenizer};

const PAGE_CHARS: usize = 6_000;

pub(crate) fn page(raw: &str, platform: Platform, offset: usize) -> Option<(String, Option<usize>)> {
    let body;
    let text = if platform == Platform::CurseForge {
        body = markdown(raw);
        body.trim()
    } else {
        raw
    };
    let mut chars = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    if offset != 0 {
        chars.nth(offset - 1)?;
    }
    let part = chars.by_ref().take(PAGE_CHARS).collect::<String>();
    if part.is_empty() && offset != 0 {
        return None;
    }
    let next = chars.next().map(|_| offset + PAGE_CHARS);
    Some((part, next))
}

fn decode(mut text: &str) -> String {
    let mut out = String::new();
    while let Some((before, after)) = text.split_once('&') {
        out.push_str(before);
        let mut stream = Stream::from(&text[before.len()..]);
        match stream.try_consume_reference() {
            Some(Reference::Char(c)) => out.push(c),
            Some(Reference::Entity("nbsp")) => out.push(' '),
            _ => {
                out.push('&');
                text = after;
                continue;
            }
        }
        text = &text[before.len() + stream.pos()..];
    }
    out.push_str(text);
    out
}

fn markdown(raw: &str) -> String {
    let mut out = String::new();
    let mut link = None;
    let mut hidden: Option<String> = None;
    let mut element = String::new();
    for token in Tokenizer::from_fragment(raw, 0..raw.len()) {
        // Preserve the original platform data if the fragment is malformed.
        let Ok(token) = token else {
            return raw.to_owned();
        };
        match token {
            Token::ElementEnd {
                end: ElementEnd::Close(_, name),
                ..
            } if hidden.is_some() => {
                if hidden
                    .as_ref()
                    .is_some_and(|tag| name.as_str().eq_ignore_ascii_case(tag))
                {
                    hidden = None;
                }
            }
            _ if hidden.is_some() => {}
            Token::ElementStart { local, .. } => {
                element = local.as_str().to_ascii_lowercase();
                let tag = element.as_str();
                match tag {
                    "style" | "script" => hidden = Some(element.clone()),
                    "p" | "div" | "br" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        if !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                        if tag == "li" {
                            out.push_str("- ");
                        } else if tag.starts_with('h') {
                            out.push_str(&"#".repeat((tag.as_bytes()[1] - b'0') as usize));
                            out.push(' ');
                        }
                    }
                    _ => {}
                }
            }
            Token::Attribute {
                local,
                value: Some(value),
                ..
            } => {
                if element == "a" && local.as_str().eq_ignore_ascii_case("href") {
                    let href = decode(value.as_str());
                    if reqwest::Url::parse(&href).is_ok_and(|u| matches!(u.scheme(), "https" | "http")) {
                        link = Some(href);
                        out.push('[');
                    }
                } else if element == "img" && local.as_str().eq_ignore_ascii_case("alt") {
                    out.push_str(&decode(value.as_str()));
                }
            }
            Token::ElementEnd {
                end: ElementEnd::Close(_, name),
                ..
            } => {
                if name.as_str().eq_ignore_ascii_case("a")
                    && let Some(href) = link.take()
                {
                    out.push_str("](");
                    out.push_str(&href);
                    out.push(')');
                }
            }
            Token::Text { text } => out.push_str(&decode(text.as_str())),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_text_preserves_content_and_unicode_continuation() {
        let cf = r#"<h2>Info</h2><p>&#x4e2d;&nbsp;&amp; more</p><ul><li><a href="https://example.org/a">Wiki</a></li></ul><script>hidden</script>"#;
        let (body, next) = page(cf, Platform::CurseForge, 0).unwrap();
        assert_eq!(body, "## Info\n中 & more\n- [Wiki](https://example.org/a)");
        assert_eq!(next, None);
        let long = format!("{}🔧", "星".repeat(PAGE_CHARS));
        let (first, next) = page(&long, Platform::Modrinth, 0).unwrap();
        let (last, end) = page(&long, Platform::Modrinth, next.unwrap()).unwrap();
        assert_eq!(first + &last, long);
        assert!(end.is_none());
        assert!(page(&long, Platform::Modrinth, usize::MAX).is_none());
    }
}
