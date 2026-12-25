use nodyn_core::reader::{About, Reader, Request};

use super::*;
use crate::people::tests::{event, reader};

fn user() -> PersonKey {
    person(0)
}

pub fn person(number: u32) -> PersonKey {
    PersonKey::from_hex(&format!("{number:064x}")).unwrap()
}

/// The user's follow list, with these people in it, oldest follow first.
pub fn list(user: PersonKey, created_at: u64, people: &[PersonKey]) -> Event {
    let tag = |person: &PersonKey| vec!["p".to_owned(), person.to_hex()];
    Event {
        tags: people.iter().map(tag).collect(),
        ..event(user, FOLLOW_LIST, created_at, "")
    }
}

/// With this list found.
pub fn following(user: PersonKey, people: &[PersonKey]) -> Follows {
    let mut follows = Follows::new(user);
    assert!(follows.add(&[list(user, 1, people)]));
    follows
}

fn request(reader: &Reader) -> Option<RequestId> {
    reader.request(Request {
        about: About::FromUser,
        kinds: vec![FOLLOW_LIST],
        limit: 1,
        until: None,
    })
}

#[test]
fn the_newest_list_wins_in_any_order() {
    let mut same_time = list(user(), 20, &[person(4)]);
    // Lower, so it counts as newer.
    same_time.id = "0".into();
    let lists = [
        list(user(), 10, &[person(1)]),
        list(user(), 20, &[person(2), person(3)]),
        same_time,
        list(person(9), 30, &[person(5)]),
    ];
    for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 0, 3, 2], [2, 3, 0, 1]] {
        let mut follows = Follows::new(user());
        for index in order {
            follows.add([&lists[index]]);
        }
        assert_eq!(follows.listing.everyone(), [person(4)], "{order:?}");
    }
    let mut follows = Follows::new(user());
    assert!(follows.add(&lists[..2]));
    assert_eq!(follows.listing.everyone(), [person(3), person(2)]);
    assert!(!follows.add(&lists[..1]));
}

#[test]
fn a_deleted_list_goes() {
    let mut follows = following(user(), &[person(1)]);
    follows.delete(&["other".into()]);
    assert_eq!(follows.nobody(), None);
    follows.delete(&["3-1".into()]);
    assert!(follows.listing.everyone().is_empty());
    assert_eq!(follows.nobody(), Some(Nobody::Looking));
}

#[tokio::test]
async fn it_says_why_nobody_is_listed() {
    let (_updates, reader) = reader().await;
    // What each relay said, then what that means once all have finished.
    for (answers, expected) in [
        (&[true, false][..], Nobody::NoList),
        (&[false, false], Nobody::Unreachable),
        (&[], Nobody::NoRelays),
    ] {
        let mut follows = Follows::new(user());
        assert_eq!(follows.nobody(), Some(Nobody::Looking));
        let asked = request(&reader);
        follows.asked(asked);
        for answer in answers {
            follows.answered(asked.unwrap(), *answer);
        }
        // Another request finishing says nothing about this one.
        follows.finished(request(&reader).unwrap());
        assert_eq!(follows.nobody(), Some(Nobody::Looking));
        follows.finished(asked.unwrap());
        assert_eq!(follows.nobody(), Some(expected));

        follows.add(&[list(user(), 1, &[])]);
        assert_eq!(follows.nobody(), Some(Nobody::Empty));
    }

    let mut follows = Follows::new(user());
    let asked = request(&reader);
    follows.asked(asked);
    follows.finished(asked.unwrap());
    follows.unavailable(Unavailable::NoRelayList);
    assert_eq!(follows.nobody(), Some(Nobody::NoRelays));
    follows.unavailable(Unavailable::SignInRelaysUnreachable);
    assert_eq!(follows.nobody(), Some(Nobody::Unreachable));
}
