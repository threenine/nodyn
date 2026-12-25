//! Splits a note into text, mentions, links and pictures.

use nostr::nips::nip19::{FromBech32, Nip19, ToBech32};
use nostr::prelude::{EventId, Url};

use crate::account::shorten_npub;
use crate::profile::{PersonKey, shorten_text, whole_text};

/// An `npub` or `note`, in characters. Both hold 32 bytes, so they are always this long.
const KEY_LENGTH: usize = 63;
/// How much of a note a mention counts for, whatever the person's name turns out to be. It is
/// the length of a shortened `npub`.
const MENTION_LENGTH: usize = 13;

const PICTURES: [&str; 11] = [
    "jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "svg", "heic", "jxl", "tiff",
];

/// A piece of a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    /// Someone the note mentions.
    Person(PersonKey),
    /// Something else on Nostr, such as a quoted note.
    Reference(Reference),
    Link(Link),
    /// A link to a picture. Never load it: that would tell its host who is reading.
    Picture(Link),
}

/// Something on Nostr that is not a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    text: String,
    /// The hex ID, if it is an event.
    pub(super) event: Option<String>,
}

impl Reference {
    /// A short form to show, such as `note1abc…wxyz`.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// An `http` or `https` address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    address: String,
    host: String,
}

impl Link {
    /// `None` if `address` is anything but a whole `http` or `https` address with a host.
    #[must_use]
    pub fn parse(address: &str) -> Option<Self> {
        if !starts_as_link(address) || address.contains(|c: char| c.is_whitespace()) {
            return None;
        }
        let url = Url::parse(address).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        Some(Self {
            address: address.to_owned(),
            host: url.host_str()?.to_owned(),
        })
    }

    /// The whole address, as written in the note. Show all of it, and open exactly this.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The host that opening it contacts. For `https://bank.example@evil.example/` that is
    /// `evil.example`. Accented names are in their encoded form, so lookalikes stand out.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Whether its path ends in a picture's file type, or the note says it is one (NIP-92).
    fn is_picture(&self, tags: &[Vec<String>]) -> bool {
        let Ok(url) = Url::parse(&self.address) else {
            return false;
        };
        let by_name = url.path().rsplit_once('.').is_some_and(|(_, file_type)| {
            PICTURES
                .iter()
                .any(|picture| file_type.eq_ignore_ascii_case(picture))
        });
        by_name || tags.iter().any(|tag| describes_picture(tag, &url))
    }
}

/// Whether this is an `imeta` tag that says `url` is a picture.
fn describes_picture(tag: &[String], url: &Url) -> bool {
    let Some(("imeta", fields)) = tag.split_first().map(|(name, rest)| (name.as_str(), rest))
    else {
        return false;
    };
    let mut fields = fields.iter().filter_map(|field| field.split_once(' '));
    let (mut same, mut picture) = (false, false);
    for (name, value) in &mut fields {
        match name {
            "url" => same |= Url::parse(value).is_ok_and(|described| described == *url),
            "m" => picture |= value.trim_start().starts_with("image/"),
            _ => {}
        }
    }
    same && picture
}

/// Cleans up a note's text, then finds what is in it. In that order, so that nothing invisible
/// can hide in a link.
pub(super) fn split(content: &str, tags: &[Vec<String>]) -> Vec<Part> {
    let text = whole_text(content);
    let mut parts = Vec::new();
    // Where the text not yet in `parts` starts, and how far it has been read.
    let (mut start, mut at) = (0, 0);
    let mut previous = None;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let found = match c {
            // Not in the middle of a word, such as "xhttps://".
            'h' | 'H' if !previous.is_some_and(|c: char| c.is_ascii_alphanumeric()) => {
                link(rest, tags)
            }
            'n' | 'N' => reference(rest),
            '#' => numbered(rest, tags),
            _ => None,
        };
        if let Some((part, length)) = found {
            if start < at {
                parts.push(Part::Text(text[start..at].to_owned()));
            }
            parts.push(part);
            at += length;
            start = at;
            previous = text[..at].chars().next_back();
        } else {
            at += c.len_utf8();
            previous = Some(c);
        }
    }
    if start < text.len() {
        parts.push(Part::Text(text[start..].to_owned()));
    }
    parts
}

fn starts_with_ignoring_case(text: &str, start: &str) -> bool {
    text.get(..start.len())
        .is_some_and(|text| text.eq_ignore_ascii_case(start))
}

fn starts_as_link(text: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|scheme| starts_with_ignoring_case(text, scheme))
}

/// The link that `text` starts with, and its length.
fn link(text: &str, tags: &[Vec<String>]) -> Option<(Part, usize)> {
    if !starts_as_link(text) {
        return None;
    }
    let word = text.split(char::is_whitespace).next()?;
    let address = without_closing_punctuation(word);
    let link = Link::parse(address)?;
    let part = if link.is_picture(tags) {
        Part::Picture(link)
    } else {
        Part::Link(link)
    };
    Some((part, address.len()))
}

/// Leaves out what belongs to the sentence around a link: closing punctuation, and closing
/// brackets that were not opened inside it.
fn without_closing_punctuation(mut address: &str) -> &str {
    while let Some(last) = address.chars().next_back() {
        let open = match last {
            ')' => '(',
            ']' => '[',
            '}' => '{',
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '…' | '’' | '”' | '»' | '。'
            | '、' | '，' | '！' | '？' | '」' | '』' | '）' => {
                address = &address[..address.len() - last.len_utf8()];
                continue;
            }
            _ => break,
        };
        let count = |bracket| address.chars().filter(|c| *c == bracket).count();
        if count(last) <= count(open) {
            break;
        }
        address = &address[..address.len() - last.len_utf8()];
    }
    address
}

/// The `nostr:` reference that `text` starts with (NIP-21), and its length.
fn reference(text: &str) -> Option<(Part, usize)> {
    const SCHEME: &str = "nostr:";
    if !starts_with_ignoring_case(text, SCHEME) {
        return None;
    }
    let rest = &text[SCHEME.len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    let mut code = &rest[..end];
    // Never read a private key, even to leave it as text.
    let kind = ["npub1", "note1", "nprofile1", "nevent1", "naddr1"]
        .into_iter()
        .find(|kind| starts_with_ignoring_case(code, kind))?;
    if matches!(kind, "npub1" | "note1") {
        // Letters can follow straight on. The code has a checksum, so this is not a guess.
        code = code.get(..KEY_LENGTH)?;
    }
    let event = |id: Option<EventId>| {
        Part::Reference(Reference {
            text: shorten_npub(code),
            event: id.map(|id| id.to_hex()),
        })
    };
    let part = match Nip19::from_bech32(&code.to_ascii_lowercase()).ok()? {
        Nip19::Pubkey(key) => Part::Person(PersonKey::from_nostr(key)),
        Nip19::Profile(profile) => Part::Person(PersonKey::from_nostr(profile.public_key)),
        Nip19::EventId(id) => event(Some(id)),
        Nip19::Event(found) => event(Some(found.event_id)),
        Nip19::Coordinate(_) => event(None),
        Nip19::Secret(_) => return None,
    };
    Some((part, SCHEME.len() + code.len()))
}

/// The older `#[0]` form that `text` starts with, which points to a tag, and its length.
fn numbered(text: &str, tags: &[Vec<String>]) -> Option<(Part, usize)> {
    let (number, _) = text.strip_prefix("#[")?.split_once(']')?;
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part = match tags.get(number.parse::<usize>().ok()?)?.as_slice() {
        [name, key, ..] if name == "p" => Part::Person(PersonKey::from_hex(key)?),
        [name, id, ..] if name == "e" => {
            let id = super::reply::event_id(id)?;
            Part::Reference(Reference {
                text: shorten_npub(&id.to_bech32().ok()?),
                event: Some(id.to_hex()),
            })
        }
        _ => return None,
    };
    Some((part, "#[]".len() + number.len()))
}

/// The start of a note, up to about `limit` characters, ending with "…". `None` if all of it
/// fits. Only text is ever cut: anything else is kept whole or left out.
#[must_use]
pub fn shorten(parts: &[Part], limit: usize) -> Option<Vec<Part>> {
    let mut left = limit;
    for (index, part) in parts.iter().enumerate() {
        let length = match part {
            Part::Text(text) => text.chars().count(),
            Part::Person(_) => MENTION_LENGTH,
            Part::Reference(reference) => reference.text.chars().count(),
            Part::Link(link) | Part::Picture(link) => link.address.chars().count(),
        };
        if length <= left {
            left -= length;
            continue;
        }
        let mut shortened = parts[..index].to_vec();
        shortened.push(Part::Text(match part {
            Part::Text(text) if left > 0 => {
                let mut text = text.clone();
                shorten_text(&mut text, left);
                text
            }
            _ => "…".to_owned(),
        }));
        return Some(shortened);
    }
    None
}
