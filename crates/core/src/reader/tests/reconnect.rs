//! Tests of trying again, and of remembering when notes were last looked for.

use super::*;

/// Starts reading from these relays, with their list on a sign-in relay that stays.
async fn reading(keys: &Keys, listed: &[&str]) -> (TestRelay, Updates, Reader) {
    let listed: Vec<_> = listed.iter().map(|url| (*url, "")).collect();
    let sign_in = TestRelay::start(Script::Answer(vec![list(keys, &listed)])).await;
    let (mut updates, reader) = start(keys, &[&sign_in.url]).await;
    assert_eq!(relays(&mut updates).await.unwrap().len(), listed.len());
    (sign_in, updates, reader)
}

async fn ask(updates: &mut Updates, reader: &Reader) -> Answer {
    let id = reader.request(own(&[1])).unwrap();
    finish(updates, id).await
}

#[tokio::test]
async fn a_relay_that_comes_back_is_read_at_once() {
    let keys = Keys::generate();
    let url = offline().await;
    let working = TestRelay::start(Script::Answer(vec![note(&keys, "a")])).await;
    let (_sign_in, mut updates, reader) = reading(&keys, &[&url, &working.url]).await;
    let answer = ask(&mut updates, &reader).await;
    let unreachable = (url.clone(), Err(RelayFailure::Unreachable));
    assert!(answer.relays.contains(&unreachable));

    let back = TestRelay::start_at(&url, Script::Answer(vec![note(&keys, "b")])).await;
    // Without reconnecting, it waits for the SDK's next attempt.
    let answer = ask(&mut updates, &reader).await;
    assert!(answer.relays.contains(&unreachable));

    reader.reconnect();
    let answer = ask(&mut updates, &reader).await;
    assert_eq!(answer.from(&back), &Ok(1));
    assert_eq!(answer.from(&working), &Ok(1));
    assert_eq!(answer.events[0].content, "b");
    // The one that worked kept its connection.
    assert_eq!((back.connections(), working.connections()), (1, 1));
    assert_eq!(answer.state(&back).failure, None);

    // Nothing is wrong now, so nothing is replaced.
    reader.reconnect();
    ask(&mut updates, &reader).await;
    assert_eq!((back.connections(), working.connections()), (1, 1));
}

#[tokio::test]
async fn a_relay_that_went_silent_gets_one_new_connection() {
    let keys = Keys::generate();
    let silent = TestRelay::start(Script::Silent).await;
    let (_sign_in, mut updates, reader) = reading(&keys, &[&silent.url]).await;
    let answer = ask(&mut updates, &reader).await;
    assert_eq!(answer.from(&silent), &Err(RelayFailure::TimedOut));
    assert_eq!(silent.connections(), 1);

    reader.reconnect();
    let answer = ask(&mut updates, &reader).await;
    assert_eq!(answer.from(&silent), &Err(RelayFailure::TimedOut));
    assert_eq!(silent.connections(), 2);
    eventually("the old connection closes", || silent.open() == 1).await;
}

/// Requests on the old connection still finish, so nothing waits for them for ever.
#[tokio::test]
async fn reconnecting_finishes_what_was_being_asked() {
    let keys = Keys::generate();
    let silent = TestRelay::start(Script::Silent).await;
    let (_sign_in, mut updates, reader) = reading(&keys, &[&silent.url]).await;
    ask(&mut updates, &reader).await;
    let waiting = reader.request(own(&[0])).unwrap();
    reader.reconnect();
    let answer = finish(&mut updates, waiting).await;
    assert!(answer.from(&silent).is_err());
}

#[tokio::test]
async fn a_relay_list_that_appears_later_is_found() {
    let keys = Keys::generate();
    let url = offline().await;
    let (mut updates, reader) = start(&keys, &[&url]).await;
    assert_eq!(
        relays(&mut updates).await,
        Err(Unavailable::SignInRelaysUnreachable)
    );
    let listed = TestRelay::start(Script::Answer(vec![note(&keys, "a")])).await;
    let empty = TestRelay::start_at(&url, Script::Answer(Vec::new())).await;

    // It answers now, but has no list.
    reader.reconnect();
    assert_eq!(relays(&mut updates).await, Err(Unavailable::NoRelayList));
    assert_eq!(empty.filters().len(), 0);
    drop(empty);

    let relays_in_it = list(&keys, &[(&listed.url, "")]);
    let sign_in = TestRelay::start_at(&url, Script::Answer(vec![relays_in_it])).await;
    reader.reconnect();
    // Asked before the list is found, and answered after.
    let answer = ask(&mut updates, &reader).await;
    assert_eq!(answer.from(&listed), &Ok(1));
    assert_eq!((sign_in.connections(), listed.connections()), (1, 1));
    // It was asked for the list and nothing else.
    assert_eq!(sign_in.filters().len(), 0);

    // There is a list now, and somebody answered, so it is not looked for again.
    reader.reconnect();
    ask(&mut updates, &reader).await;
    assert_eq!(sign_in.connections(), 1);
}

#[tokio::test]
async fn a_newer_list_is_looked_for_after_an_offline_start() {
    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let old = TestRelay::start(Script::Answer(Vec::new())).await;
    let new = TestRelay::start(Script::Answer(vec![note(&keys, "a")])).await;
    let dated = |time, relay: &TestRelay| {
        EventBuilder::new(Kind::RelayList, "")
            .tag(Tag::parse(["r", &relay.url]).unwrap())
            .custom_created_at(Timestamp::from_secs(time))
            .finalize(&keys)
            .unwrap()
    };
    let sign_in = TestRelay::start(Script::Answer(vec![dated(1, &old)])).await;
    let url = sign_in.url.clone();
    let (mut updates, reader) = start_with(&keys, &[&url], &accounts).await;
    ask(&mut updates, &reader).await;
    drop((updates, reader, sign_in));

    // The saved list is used, and nobody can say whether there is a newer one.
    let silent = TestRelay::start_at(&url, Script::Silent).await;
    drop(old);
    let (mut updates, reader) = start_with(&keys, &[&url], &accounts).await;
    relays(&mut updates).await.unwrap();
    ask(&mut updates, &reader).await;
    sleep(TIMEOUTS.lookup + Duration::from_millis(300)).await;
    drop(silent);

    let _sign_in = TestRelay::start_at(&url, Script::Answer(vec![dated(2, &new)])).await;
    reader.reconnect();
    loop {
        if let Update::Relays(states) = next(&mut updates).await {
            assert_eq!(states[0].address.as_str(), new.url);
            break;
        }
    }
    let answer = ask(&mut updates, &reader).await;
    assert_eq!(answer.from(&new), &Ok(1));
}

#[tokio::test]
async fn when_notes_were_last_looked_for_is_kept_until_sign_out() {
    /// What reading reports before anything about relays.
    async fn last_checked(updates: &mut Updates) -> Option<u64> {
        match next(updates).await {
            Update::LastChecked(NotesOf::User, time) => Some(time),
            Update::Unavailable(_) => None,
            other => panic!("unexpected {other:?}"),
        }
    }

    let keys = Keys::generate();
    let folder = tempfile::tempdir().unwrap();
    let accounts = Accounts::at(folder.path());
    let (mut updates, reader) = start_with(&keys, &[], &accounts).await;
    assert_eq!(last_checked(&mut updates).await, None);
    reader.save_checked(NotesOf::User, 1_798_000_000);
    reader.save_checked(NotesOf::Followed, 1_798_000_001);
    ask(&mut updates, &reader).await;
    drop((updates, reader));

    let (mut updates, reader) = start_with(&keys, &[], &accounts).await;
    assert_eq!(last_checked(&mut updates).await, Some(1_798_000_000));
    let feed = next(&mut updates).await;
    assert!(matches!(
        feed,
        Update::LastChecked(NotesOf::Followed, 1_798_000_001)
    ));
    // A time still to come means the clock was wrong.
    reader.save_checked(NotesOf::User, u64::MAX);
    reader.save_checked(NotesOf::Followed, u64::MAX);
    ask(&mut updates, &reader).await;
    drop((updates, reader));

    let (updates_, reader) = start_with(&keys, &[], &accounts).await;
    updates = updates_;
    assert_eq!(last_checked(&mut updates).await, None);
    drop((updates, reader));
    // Waits for the file to be closed.
    accounts.remove_all_except(Some("")).await.unwrap();
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);

    let account = folder.path().join(keys.public_key().to_hex());
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("checked"), "not a time").unwrap();
    let (mut updates, _reader) = start_with(&keys, &[], &accounts).await;
    assert_eq!(last_checked(&mut updates).await, None);
}
