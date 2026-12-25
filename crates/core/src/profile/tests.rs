use std::collections::HashSet;

use super::text;
use super::*;

const HEX: &str = "82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2";
const NPUB: &str = "npub1sg6plzptd64u62a878hep2kev88swjh3tw00gjsfl8f237lmu63q0uf63m";

fn key(byte: u8) -> PersonKey {
    PersonKey([byte; 32])
}

#[test]
fn keys_are_checked_and_shown_as_npub() {
    let key = PersonKey::from_hex(HEX).unwrap();
    assert_eq!(key.to_hex(), HEX);
    assert_eq!(key.npub(), NPUB);
    assert_eq!(key.short_npub(), "npub1sg6p…f63m");
    for wrong in [
        "",
        "82341f",
        NPUB,
        &HEX.replace('8', "g"),
        &format!("{HEX}00"),
    ] {
        assert_eq!(PersonKey::from_hex(wrong), None, "{wrong}");
    }
}

/// If this fails, everyone's avatar has changed.
#[test]
fn avatars_never_change() {
    let drawn = |key: PersonKey| {
        let avatar = key.avatar();
        let sizes: String = avatar
            .dots
            .iter()
            .map(|dot| match dot {
                DotSize::Small => 's',
                DotSize::Medium => 'm',
                DotSize::Large => 'l',
            })
            .collect();
        (sizes, avatar.highlighted)
    };
    let expected = [
        (key(0), "lmllllmlm", 1),
        (key(1), "mslsmlsms", 0),
        (key(255), "lmlllmmsl", 6),
        (PersonKey::from_hex(HEX).unwrap(), "lmmlssmll", 4),
    ];
    for (key, sizes, highlighted) in expected {
        assert_eq!(drawn(key), (sizes.to_owned(), highlighted), "{key:?}");
    }
}

#[test]
fn every_byte_of_the_key_changes_the_avatar() {
    let mut seen = HashSet::from([key(7).avatar()]);
    for index in 0..32 {
        let mut bytes = [7; 32];
        bytes[index] = 8;
        assert!(seen.insert(PersonKey(bytes).avatar()), "byte {index}");
    }
    // Every size and place gets used.
    let places: HashSet<usize> = seen.iter().map(|avatar| avatar.highlighted).collect();
    assert_eq!(places.len(), 9);
}

#[test]
fn names_fall_back_from_display_name_to_name() {
    for (content, expected) in [
        (r#"{"display_name":"Mari","name":"mari_h"}"#, Some("Mari")),
        (r#"{"display_name":"","name":"mari_h"}"#, Some("mari_h")),
        (r#"{"display_name":" \n ","name":"mari_h"}"#, Some("mari_h")),
        // Invisible: joiners, a direction mark, a blank letter, then a mark on nothing.
        (
            r#"{"display_name":"\u200d\u200c","name":"mari_h"}"#,
            Some("mari_h"),
        ),
        (
            r#"{"display_name":"\u202e","name":"mari_h"}"#,
            Some("mari_h"),
        ),
        (
            r#"{"display_name":"\u3164","name":"mari_h"}"#,
            Some("mari_h"),
        ),
        (
            r#"{"display_name":"\u0301","name":"mari_h"}"#,
            Some("mari_h"),
        ),
        (r#"{"name":"mari_h"}"#, Some("mari_h")),
        (r#"{"name":""}"#, None),
        ("{}", None),
    ] {
        assert_eq!(Profile::parse(content).name(), expected, "{content}");
    }
}

#[test]
fn a_field_with_the_wrong_type_does_not_lose_the_others() {
    let profile = Profile::parse(
        r#"{"display_name":7,"name":"mari_h","nip05":["a"],"about":"Hello","picture":{}}"#,
    );
    assert_eq!(profile.name(), Some("mari_h"));
    assert_eq!((profile.nip05(), profile.about()), (None, Some("Hello")));
}

#[test]
fn a_repeated_field_uses_the_last() {
    let profile = Profile::parse(r#"{"name":"first","name":"last"}"#);
    assert_eq!(profile.name(), Some("last"));
}

#[test]
fn unreadable_profiles_are_empty() {
    let nested = format!(
        "{{\"name\":{}{}}}",
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    for content in ["", "null", "[]", "\"name\"", "{\"name\":\"mari", &nested] {
        assert_eq!(Profile::parse(content), Profile::default());
    }
}

#[test]
fn very_long_text_is_shortened() {
    let long = "wide ".repeat(200_000);
    let content = serde_json::json!({"name": long, "nip05": long, "about": long}).to_string();
    let profile = Profile::parse(&content);
    for (text, limit) in [
        (profile.name(), 100),
        (profile.nip05(), 255),
        (profile.about(), 2000),
    ] {
        let text = text.unwrap();
        assert!(text.ends_with('…'));
        // Up to a space less, because one is never left before the "…".
        assert!((limit - 1..=limit).contains(&text.chars().count()));
    }
    let exact = "a".repeat(100);
    assert_eq!(text::name(&exact), Some(exact));
    let over = text::name(&"a".repeat(101)).unwrap();
    assert_eq!(over, format!("{}…", "a".repeat(99)));
}

#[test]
fn names_are_one_line_and_descriptions_keep_theirs() {
    let written = " One\r\n two\t\u{2003}three\n\n \n\nfour\n";
    assert_eq!(text::name(written).unwrap(), "One two three four");
    assert_eq!(note_text(written), "One\ntwo three\n\nfour");
    assert_eq!(note_text(" \n"), "");
}

#[test]
fn control_and_direction_characters_are_removed() {
    let hidden = "\0\u{7}\u{1b}\u{7f}\u{9b}\u{61c}\u{200b}\u{200e}\u{200f}\u{202a}\u{202b}\
                  \u{202c}\u{202d}\u{202e}\u{2060}\u{2066}\u{2067}\u{2068}\u{2069}\u{feff}\
                  \u{ad}\u{e0041}";
    for c in hidden.chars() {
        let written = format!("ma{c}ri");
        assert_eq!(text::name(&written).as_deref(), Some("mari"), "{c:?}");
        assert_eq!(note_text(&written), "mari", "{c:?}");
    }
}

#[test]
fn emoji_and_other_scripts_are_left_alone() {
    for text in [
        // A family, a heart on fire, a keycap, a skin tone, and the flag of Wales.
        "👨‍👩‍👧‍👦",
        "❤️‍🔥",
        "1️⃣",
        "👋🏽",
        "🏴\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
        "عربي مرحبا",
        "می\u{200c}خواهم",
        "日本語の名前",
        "葛\u{e0100}城",
        "क्ष\u{200d}त्रिय",
        "မြို့",
        "ที่นี่",
        // Vietnamese, with its marks as separate characters.
        "Vie\u{323}\u{302}t",
    ] {
        assert_eq!(text::name(text).as_deref(), Some(text));
    }
}

#[test]
fn stacked_marks_are_limited() {
    let marks: String = ('\u{300}'..='\u{32f}').collect();
    assert_eq!(
        text::name(&format!("Z{marks}a{marks}")).unwrap(),
        "Z\u{300}\u{301}a\u{300}\u{301}"
    );
    // A joiner is not a new letter to stack more on.
    let joined = text::name("Z\u{300}\u{301}\u{200d}\u{302}\u{303}").unwrap();
    assert_eq!(joined, "Z\u{300}\u{301}\u{200d}");
    // These do not count as stacking, but some fonts pile them up when repeated.
    let thai = format!("ก{}", "\u{e47}".repeat(50));
    assert_eq!(text::name(&thai).unwrap(), "ก\u{e47}");
}
