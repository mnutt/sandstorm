//! Plain text shared by the inbox and Web Push. Reserve room for all four
//! defaults before spending the remaining BSON budget on translations.
use super::presentation::{at, string};
use crate::sandstorm_capnp::util_capnp::localized_text;
use mongodb::bson::{self, doc, Bson, Document};

pub(super) fn clean(value: &str, limit: usize, multiline: bool) -> String {
    let mut result = String::new();
    let mut space = false;
    let mut breaks = 0;
    let mut previous_cr = false;
    for c in value.chars().take(limit * 4) {
        let crlf = previous_cr && c == '\n';
        previous_cr = c == '\r';
        if crlf {
            continue;
        }
        match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => continue,
            '\n' | '\r' if multiline => {
                breaks = (breaks + 1).min(2);
                continue;
            }
            c if c.is_control() || c.is_whitespace() => {
                space = true;
                continue;
            }
            _ => {}
        }
        if !result.is_empty() {
            if breaks > 0 {
                result.push_str(if breaks == 1 { "\n" } else { "\n\n" });
            } else if space {
                result.push(' ');
            }
        }
        space = false;
        breaks = 0;
        result.push(c);
    }
    if result.chars().count() > limit {
        result = result.chars().take(limit - 1).collect();
        result.push('…');
    }
    result
}

pub(super) fn read(
    text: localized_text::Reader<'_>,
    limit: usize,
    multiline: bool,
) -> capnp::Result<Document> {
    let default = clean(text.get_default_text()?.to_str()?, limit, multiline);
    let mut translations = Vec::new();
    for item in text.get_localizations()?.iter().take(12) {
        let locale = item.get_locale()?.to_str()?;
        if valid_locale(locale) {
            let value = clean(item.get_text()?.to_str()?, limit, multiline);
            if !value.is_empty() {
                translations.push(doc! {"locale":locale,"text":value});
            }
        }
    }
    Ok(doc! {"defaultText":default,"localizations":translations})
}

fn valid_locale(tag: &str) -> bool {
    (1..=35).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(super) fn bounded(action: Option<&Document>, details: &Document) -> (Document, Document) {
    let empty = Document::new();
    let action = action.unwrap_or(&empty);
    let default = clean(action.get_str("defaultText").unwrap_or_default(), 80, false);
    let mut text = doc! {"defaultText":&default};
    // Reserve 256 bytes for the four field names, BSON wrappers and array
    // headers, then account for each optional translation including its index.
    let defaults: usize = details
        .values()
        .filter_map(Bson::as_document)
        .filter_map(|v| v.get_str("defaultText").ok())
        .map(str::len)
        .sum();
    let mut remaining = 8192usize.saturating_sub(256 + default.len() + defaults);
    let mut attach = |field: &mut Document, source: &Document, verb: bool| {
        let mut accepted = Vec::new();
        for item in source
            .get_array("localizations")
            .into_iter()
            .flatten()
            .take(12)
            .filter_map(Bson::as_document)
        {
            let item = if verb {
                let locale = string(item, "locale");
                let value = clean(item.get_str("text").unwrap_or_default(), 80, false);
                if !valid_locale(&locale) || value.is_empty() {
                    continue;
                }
                doc! {"locale":locale,"text":value}
            } else {
                item.clone()
            };
            let size = bson::serialize_to_vec(&item).map_or(8192, |v| v.len() + 4);
            if size <= remaining {
                remaining -= size;
                accepted.push(item);
            }
        }
        if !accepted.is_empty() {
            field.insert("localizations", accepted);
        }
    };
    attach(&mut text, action, true);
    let mut fields = Document::new();
    for (name, value) in details {
        if let Some(source) = value.as_document() {
            let mut field = doc! {"defaultText":string(source,"defaultText")};
            attach(&mut field, source, false);
            fields.insert(name, field);
        }
    }
    (text, fields)
}

pub fn languages(mut tag: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if tag.is_empty() {
            return None;
        }
        let current = tag;
        tag = tag.rsplit_once('-').map_or("", |(prefix, _)| prefix);
        Some(current)
    })
}
pub(super) fn localized(row: &Document, key: &str, lang: &str) -> String {
    let Some(v) = at(row, key).and_then(Bson::as_document) else {
        return String::new();
    };
    if let Ok(items) = v.get_array("localizations") {
        for tag in languages(lang) {
            for item in items.iter().filter_map(Bson::as_document) {
                if string(item, "locale").eq_ignore_ascii_case(tag) {
                    let text = string(item, "text");
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
        }
    }
    string(v, "defaultText")
}
pub(super) fn lines(row: &Document, lang: &str, action: &str, grain: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for key in ["details.thread", "details.caption", "details.body"] {
        let text = localized(row, key, lang);
        if !text.is_empty() && text != grain && text != action && !lines.contains(&text) {
            lines.push(text);
        }
    }
    lines
}

#[test]
fn normalized_localized_activity() {
    assert_eq!(clean("  abc\u{202e}\tdef\0 ", 80, false), "abc def");
    assert_eq!(clean("a\r\nb", 80, true), "a\nb");
    assert_eq!(clean("😀😀😀😀", 3, false), "😀😀…");
    let mut details = doc! {"caption":{"localizations":[{"locale":"zh-Hant","text":"hello"}]},
    "thread":{"defaultText":"hello"},"body":{"defaultText":"😀".repeat(1024),
    "localizations":vec![doc!{"locale":"fr","text":"a".repeat(1024)};12]}};
    let (text, bounded) = bounded(None, &details);
    details = doc! {"details":bounded,"text":text};
    assert!(bson::serialize_to_vec(&details).unwrap().len() <= 8192);
    assert_eq!(
        localized(&details, "details.caption", "zh-Hant-TW"),
        "hello"
    );
    assert_eq!(lines(&details, "zh-Hant-TW", "", "").len(), 2);
}
