use super::*;
use crate::follows::tests::{following, person};
use crate::people::tests::{event, reader};

fn follower(person: PersonKey, follows: bool) -> Follower {
    Follower { person, follows }
}

fn found(people: &[PersonKey]) -> Vec<Follower> {
    people
        .iter()
        .map(|person| follower(*person, true))
        .collect()
}

/// With these found, by a search that is over.
pub fn followed_by(people: &[PersonKey], relays: usize, checked: usize) -> Followers {
    let mut followers = Followers {
        searched: true,
        search: Some(FollowerSearch {
            relays,
            checked,
            limited: false,
        }),
        ..Followers::default()
    };
    followers.add(&found(people));
    followers
}

async fn named(names: &[(u32, &str)]) -> People {
    let (_updates, reader) = reader().await;
    let request = reader.request_saved(vec![0]).unwrap();
    let mut people = People::default();
    for (number, name) in names {
        let profile = format!(r#"{{"name":"{name}"}}"#);
        people.add(request, &event(person(*number), 0, 1, &profile));
    }
    people
}

#[tokio::test]
async fn people_the_user_follows_come_first_then_by_name() {
    let people = named(&[(1, "zoe"), (2, "Bob"), (3, "adam"), (4, "Cat")]).await;
    let follows = following(person(0), &[person(1), person(4), person(6)]);
    let mut followers = followed_by(&[5, 3, 6, 2, 1, 4].map(person), 1, 1);
    followers.arrange(&follows, &people);
    assert_eq!(followers.listing.everyone(), [4, 1, 6, 3, 2, 5].map(person));
}

#[test]
fn nobody_moves_until_they_are_put_in_order() {
    let (follows, people) = (following(person(0), &[person(9)]), People::default());
    let mut followers = followed_by(&[person(3), person(4)], 1, 1);
    followers.arrange(&follows, &people);
    // Two join, who belong at the top, and one leaves.
    followers.add(&found(&[person(9), person(1)]));
    followers.add(&[follower(person(3), false)]);
    let waiting = [3, 4, 9, 1].map(person);
    assert_eq!(followers.listing.everyone(), waiting);
    // The number is right meanwhile.
    assert_eq!(followers.all().len(), 3);

    followers.is_pointed_at = true;
    followers.arrange_unseen(&follows, &people);
    assert_eq!(followers.listing.everyone(), waiting);
    followers.is_pointed_at = false;
    followers.arrange_unseen(&follows, &people);
    assert_eq!(followers.listing.everyone(), [9, 1, 4].map(person));

    // Someone who comes straight back is listed once.
    followers.add(&[follower(person(1), false)]);
    followers.add(&found(&[person(1)]));
    assert_eq!(followers.listing.everyone(), [9, 1, 4].map(person));
}

#[tokio::test]
async fn it_says_how_far_a_search_has_got() {
    let (_updates, reader) = reader().await;
    let mut followers = Followers::default();
    assert_eq!(followers.status(), Status::Looking);
    followers.ask(&reader);
    let request = followers.request.unwrap();
    followers.ask(&reader);
    assert_eq!(followers.request, Some(request), "one at a time");
    let search = |relays, checked| FollowerSearch {
        relays,
        checked,
        limited: true,
    };
    followers.progress(request, search(3, 2));
    assert_eq!(followers.status(), Status::Looking);
    assert!(followers.is_limited());

    assert!(!followers.finished(reader.request_saved(vec![]).unwrap()));
    assert!(followers.finished(request));
    let status = Status::Checked {
        checked: 2,
        relays: 3,
    };
    assert_eq!(followers.status(), status);

    // None of the relays is known.
    followers.ask(&reader);
    followers.finished(followers.request.unwrap());
    assert_eq!(followers.status(), Status::NoRelays);
    followers.unavailable(Some(Unavailable::SignInRelaysUnreachable));
    assert_eq!(followers.status(), Status::Unreachable);
    followers.search = Some(search(0, 0));
    assert_eq!(followers.status(), Status::NoReadRelays);
}
