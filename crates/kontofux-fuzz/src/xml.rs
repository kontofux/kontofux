/* xml.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A generator for XML formats: keeps a valid document's structure and
//! replaces element text and attribute values with interesting ones, and
//! repeats or drops whole elements. Inputs made this way get past the XML
//! parser to the code that interprets the values.

use crate::rng::Rng;

/// A variant of `document` (UTF-8 XML) with some text and attribute values
/// replaced by entries of `values`, and possibly one element repeated or
/// removed.
pub fn mutate_values(rng: &mut Rng, document: &[u8], values: &[&str]) -> Vec<u8> {
    let text = String::from_utf8_lossy(document);
    let mut out = String::with_capacity(text.len() + 64);
    let mut rest: &str = &text;
    // One in four values changes, at least one on average in a document.
    while !rest.is_empty() {
        if let Some(tag_end) = rest.starts_with('<').then(|| rest.find('>')).flatten() {
            let tag = &rest[..=tag_end];
            out.push_str(&mutate_attributes(rng, tag, values));
            rest = &rest[tag_end + 1..];
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let value = &rest[..end];
            if !value.trim().is_empty() && rng.one_in(4) && !values.is_empty() {
                let value: &&str = rng.pick(values);
                out.push_str(value);
            } else {
                out.push_str(value);
            }
            rest = &rest[end..];
        }
    }
    if rng.one_in(3) {
        restructure(rng, &mut out);
    }
    out.into_bytes()
}

fn mutate_attributes(rng: &mut Rng, tag: &str, values: &[&str]) -> String {
    if values.is_empty() || !tag.contains('"') || !rng.one_in(4) {
        return tag.to_owned();
    }
    // Replace the value of one quoted attribute.
    let quotes: Vec<usize> = tag.match_indices('"').map(|(at, _)| at).collect();
    if quotes.len() < 2 {
        return tag.to_owned();
    }
    let pair = rng.below(quotes.len() / 2) * 2;
    let (open, close) = (quotes[pair], quotes[pair + 1]);
    format!("{}{}{}", &tag[..=open], rng.pick(values).replace('"', "&quot;"), &tag[close..])
}

/// Repeats or removes one complete element `<Name ...>...</Name>`.
fn restructure(rng: &mut Rng, document: &mut String) {
    let starts: Vec<usize> = document
        .match_indices('<')
        .map(|(at, _)| at)
        .filter(|&at| document[at + 1..].starts_with(|c: char| c.is_ascii_alphabetic()))
        .collect();
    if starts.is_empty() {
        return;
    }
    let start = starts[rng.below(starts.len())];
    let name_end = document[start + 1..]
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == ':' || c == '-' || c == '_'))
        .map_or(document.len(), |at| start + 1 + at);
    let close = format!("</{}>", &document[start + 1..name_end]);
    let Some(close_at) = document[start..].find(&close).map(|at| start + at + close.len()) else { return };
    let element = document[start..close_at].to_owned();
    if rng.one_in(2) {
        document.replace_range(start..close_at, "");
    } else {
        let most = if rng.one_in(8) { 200 } else { 3 };
        let times = 1 + rng.below(most);
        document.insert_str(close_at, &element.repeat(times));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_change_but_structure_stays() {
        let document = br#"<a x="1"><b>text</b><b>more</b></a>"#;
        let mut rng = Rng::new(5);
        let variants: Vec<String> =
            (0..200).map(|_| String::from_utf8(mutate_values(&mut rng, document, &["NEW"])).unwrap()).collect();
        assert!(variants.iter().any(|v| v.contains("<b>NEW</b>")));
        assert!(variants.iter().any(|v| v.contains(r#"x="NEW""#)));
        assert!(variants.iter().any(|v| v.matches("<b>").count() > 2));
        assert!(variants.iter().any(|v| !v.contains("<b>text</b>")));
    }
}
