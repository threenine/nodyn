use nostr::nips::nip19::{Nip19Event, Nip19Profile, ToBech32};
use nostr::prelude::{EventId, SecretKey};

use super::*;
use crate::profile::PersonKey;

fn person(byte: u8) -> PersonKey {
    PersonKey::from_hex(&hex(byte)).unwrap()
}

fn hex(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}

fn note_code(byte: u8) -> String {
    EventId::from_hex(&hex(byte)).unwrap().to_bech32().unwrap()
}

fn read(content: &str, tags: &[&[&str]]) -> Note {
    Note::read(&Event {
        id: hex(1),
        author: hex(2),
        created_at: 1,
        kind: 1,
        tags: tags
            .iter()
            .map(|tag| tag.iter().map(ToString::to_string).collect())
            .collect(),
        content: content.into(),
        signature: String::new(),
    })
}

/// The parts of a note in a form that is easy to compare. People are named after their key's
/// first byte.
fn parts(content: &str, tags: &[&[&str]]) -> Vec<String> {
    read(content, tags).parts.iter().map(show).collect()
}

fn show(part: &Part) -> String {
    match part {
        Part::Text(text) => text.clone(),
        Part::Person(key) => format!("<person {}>", &key.to_hex()[..2]),
        Part::Reference(reference) => format!("<reference {}>", reference.text()),
        Part::Link(link) => format!("<link {}>", link.address()),
        Part::Picture(link) => format!("<picture {}>", link.address()),
    }
}

#[test]
fn people_are_found_by_both_codes() {
    let npub = person(9).npub();
    let nprofile = Nip19Profile::new(person(8).to_nostr(), [])
        .to_bech32()
        .unwrap();
    assert_eq!(
        parts(
            &format!("With nostr:{npub}, and nostr:{nprofile}'s dog."),
            &[]
        ),
        ["With ", "<person 09>", ", and ", "<person 08>", "'s dog."]
    );
    // Text on both sides, with no space.
    assert_eq!(
        parts(&format!("(cnostr:{npub}and"), &[]),
        ["(c", "<person 09>", "and"]
    );
    assert_eq!(
        parts(&format!("NOSTR:{}", npub.to_uppercase()), &[]),
        ["<person 09>"]
    );
}

#[test]
fn other_references_are_shortened() {
    let note = note_code(5);
    let nevent = Nip19Event::new(EventId::from_hex(&hex(6)).unwrap())
        .to_bech32()
        .unwrap();
    let short = |code: &str| format!("<reference {}…{}>", &code[..9], &code[code.len() - 4..]);
    assert_eq!(
        parts(&format!("nostr:{note} nostr:{nevent}"), &[]),
        [short(&note), " ".into(), short(&nevent)]
    );
}

#[test]
fn invalid_references_stay_as_text() {
    let npub = person(9).npub();
    // One letter changed, so the checksum is wrong.
    let wrong = npub.replacen("npub1p", "npub1q", 1);
    assert_ne!(wrong, npub);
    let nsec = SecretKey::from_hex(&hex(3)).unwrap().to_bech32().unwrap();
    for text in [
        format!("nostr:{wrong}"),
        format!("nostr:{}", &npub[..40]),
        format!("nostr:{nsec}"),
        "nostr:".into(),
        "nostr:é".into(),
        // Without the scheme it could be about the code itself.
        npub,
    ] {
        assert_eq!(parts(&text, &[]), [text]);
    }
}

#[test]
fn numbered_mentions_point_to_a_tag() {
    let (key, id) = (hex(9), hex(5));
    let tags: &[&[&str]] = &[&["p", &key], &["e", &id], &["t", "tea"], &["p", "wrong"]];
    let note = note_code(5);
    let reference = format!("<reference {}…{}>", &note[..9], &note[59..]);
    assert_eq!(
        parts("#[0] and#[1]", tags),
        ["<person 09>", " and", &reference]
    );
    for text in ["#[2]", "#[3]", "#[4]", "#[]", "#[+0]", "#[0", "#tea"] {
        assert_eq!(parts(text, tags), [text]);
    }
}

#[test]
fn links_are_whole_and_leave_the_sentence_alone() {
    for (text, expected) in [
        (
            "See https://a.org/x, then",
            vec!["See ", "<link https://a.org/x>", ", then"],
        ),
        (
            "https://a.org/?q=1#top!",
            vec!["<link https://a.org/?q=1#top>", "!"],
        ),
        (
            "(https://a.org/x_(y))",
            vec!["(", "<link https://a.org/x_(y)>", ")"],
        ),
        (
            "[a](https://a.org/x).",
            vec!["[a](", "<link https://a.org/x>", ")."],
        ),
        ("“http://a.org”", vec!["“", "<link http://a.org>", "”"]),
        (
            "https://exämple.org/é",
            vec!["<link https://exämple.org/é>"],
        ),
        ("見てhttps://a.org", vec!["見て", "<link https://a.org>"]),
        ("HTTPS://A.org", vec!["<link HTTPS://A.org>"]),
        (
            "https://a.org\nhttps://b.org",
            vec!["<link https://a.org>", "\n", "<link https://b.org>"],
        ),
        // Hidden characters go before links are looked for.
        ("https://a\u{200b}.org", vec!["<link https://a.org>"]),
    ] {
        assert_eq!(parts(text, &[]), expected, "{text}");
    }
}

#[test]
fn only_web_addresses_are_links() {
    for text in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ftp://a.org",
        "a.org",
        "https://",
        "https:a.org",
        "xhttps://a.org",
        "http",
    ] {
        assert_eq!(parts(text, &[]), [text]);
        assert_eq!(Link::parse(text), None, "{text}");
    }
    assert_eq!(Link::parse("https://a.org/ --help"), None);
}

#[test]
fn the_host_is_where_the_link_really_goes() {
    for (address, host) in [
        ("https://bank.example@evil.example/", "evil.example"),
        ("https://user:pass@a.org:8080/x", "a.org"),
        ("https://good.example\\@evil.example", "good.example"),
        ("https://exämple.org", "xn--exmple-cua.org"),
        ("http://[::1]/", "[::1]"),
    ] {
        let link = Link::parse(address).unwrap();
        assert_eq!((link.address(), link.host()), (address, host));
    }
}

#[test]
fn pictures_are_known_by_name_or_by_tag() {
    let tags: &[&[&str]] = &[
        &["imeta", "url https://a.org/1", "m image/png"],
        &["imeta", "url https://a.org/2", "m video/mp4"],
        &["imeta", "m image/png"],
        &["imeta"],
    ];
    for (address, picture) in [
        ("https://a.org/a.jpg", true),
        ("https://a.org/a.WebP?w=1#x", true),
        ("https://a.org/1", true),
        ("https://a.org/2", false),
        ("https://a.org/3", false),
        ("https://a.org/?a.jpg", false),
        ("https://jpg", false),
        ("https://a.org/jpg", false),
    ] {
        let kind = if picture { "picture" } else { "link" };
        assert_eq!(
            parts(address, tags),
            [format!("<{kind} {address}>")],
            "{address}"
        );
    }
}

#[test]
fn a_shortened_note_never_shows_part_of_a_link() {
    let link = "https://a.org/abcdefgh";
    let shortened = |text: &str, limit| {
        shorten(&read(text, &[]).parts, limit)
            .map(|parts| parts.iter().map(show).collect::<Vec<_>>())
    };
    let text = format!("Look: {link} now");
    let full = format!("<link {link}>");
    // Every place the cut could fall.
    for limit in 1..text.len() {
        let parts = shortened(&text, limit).unwrap();
        assert!(parts.last().unwrap().ends_with('…'), "{parts:?}");
        for part in parts {
            assert!(part == full || !part.contains("http"), "{limit}: {part}");
        }
    }
    assert_eq!(shortened(&text, text.len()), None);
    assert_eq!(shortened(&text, 8), Some(vec!["Look: ".into(), "…".into()]));
    assert_eq!(shortened("Prynhawn da", 6), Some(vec!["Prynh…".into()]));
}

#[test]
fn long_notes_are_read_whole() {
    let link = "https://a.org/x";
    let text = format!("{} {link}", "a".repeat(3000));
    assert_eq!(parts(&text, &[]).last().unwrap(), &format!("<link {link}>"));
}

/// Which note a reply answers, by the first byte of its ID.
fn answered(content: &str, tags: &[&[&str]]) -> Option<String> {
    let reply = read(content, tags).reply?;
    // Asks for the ID, which is only used if no author is named.
    let mut asked = None;
    let _ = reply.answers(person(1), |id| {
        asked = Some(id[..2].to_owned());
        true
    });
    asked
}

/// What it covers, the text, the tags, and the ID of the note answered.
type Case<'a> = (&'a str, &'a str, &'a [&'a [&'a str]], Option<&'a str>);

#[test]
fn replies_are_told_from_quotes_and_mentions() {
    let (a, b, c) = (hex(0xa), hex(0xb), hex(0xc));
    let quote = format!("nostr:{}", note_code(0xa));
    let cases: [Case<'_>; 14] = [
        ("nothing", "", &[], None),
        ("root only", "", &[&["e", &a, "", "root"]], Some("0a")),
        (
            "marked, in either order",
            "",
            &[&["e", &a, "", "reply"], &["e", &b, "", "root"]],
            Some("0a"),
        ),
        (
            "unmarked: the last",
            "",
            &[&["e", &a], &["e", &b], &["e", &c, "wss://a.org"]],
            Some("0c"),
        ),
        (
            "marked and unmarked",
            "",
            &[&["e", &a, "", "root"], &["e", &b]],
            Some("0a"),
        ),
        ("mention only", "", &[&["e", &a, "", "mention"]], None),
        (
            "mention and unmarked",
            "",
            &[&["e", &b], &["e", &a, "", "mention"]],
            Some("0b"),
        ),
        ("quoted by tag", "", &[&["e", &a], &["q", &a]], None),
        ("quote tag alone", "", &[&["q", &a]], None),
        ("quoted in the text", &quote, &[&["e", &a]], None),
        ("quoted by number", "#[0]", &[&["e", &a]], None),
        (
            "quotes one, answers another",
            &quote,
            &[&["e", &b], &["e", &a]],
            Some("0b"),
        ),
        (
            "answers and quotes the same note",
            &quote,
            &[&["e", &a, "", "reply"], &["q", &a]],
            Some("0a"),
        ),
        (
            "invalid",
            "",
            &[&["e"], &["e", "0a"], &[], &["e", "x", "", "reply"]],
            None,
        ),
    ];
    for (what, content, tags, expected) in cases {
        assert_eq!(answered(content, tags).as_deref(), expected, "{what}");
    }
}

#[test]
fn who_is_answered_is_found_in_order() {
    let id = hex(0xa);
    let (user, author, tagged) = (person(1), person(2), person(3));
    let (author_hex, tagged_hex, other_hex) = (author.to_hex(), tagged.to_hex(), hex(4));
    let who = |content: &str, tags: &[&[&str]], own: bool| {
        read(content, tags)
            .reply
            .unwrap()
            .answers(user, |event| own && event == hex(0xa))
    };
    let named: &[&str] = &["e", &id, "", "reply", &author_hex];
    let unnamed: &[&str] = &["e", &id, "", "reply"];
    let p: &[&str] = &["p", &tagged_hex];

    assert_eq!(who("", &[named, p], true), Some(author));
    assert_eq!(who("", &[unnamed, p], true), Some(user));
    assert_eq!(who("", &[unnamed, p], false), Some(tagged));
    // The same person twice is still one.
    assert_eq!(who("", &[unnamed, p, p], false), Some(tagged));
    assert_eq!(
        who("", &[unnamed, p, &["p", &other_hex]], false),
        None,
        "two people"
    );
    let mention = format!("nostr:{}", tagged.npub());
    assert_eq!(who(&mention, &[unnamed, p], false), None, "mentioned");
    assert_eq!(who("", &[unnamed], false), None);
}
