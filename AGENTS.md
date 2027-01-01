# Nodyn Source: Agent Context

Read this before changing code in this repository.

Product context, requirements and decisions live outside this repository, in the threenine
workspace at `10-products/nodyn/` (tracking issue threenine/workspace#92). Read
`product-brief.md`, `architecture/README.md` and `skills/branching-strategy.md` there before
architecture or branch work.

## Rules

- **No private keys.** No code path may accept, store, generate or log the user's nsec,
  `ncryptsec` or hex private key. Signing, encryption and decryption go only through NIP-46.
  The NIP-46 client keypair and bunker URI go in the system keyring, never in config, cache
  or logs.
- `crates/core` has no UI code. Wrap `nostr-sdk` and `nostr-connect` behind Nodyn's own traits
  there; their APIs still break between minor versions.
- `nodyn-core`'s `signer` feature (NIP-46 via `nostr-connect`, keyring via `oo7`) is enabled
  only by the app. The applet must not enable it: it reads the signed-in `npub` from the shared
  account state (`nodyn_core::account`) and never talks to a signer.
- After connecting, the app asks the signer which relays to use (`RemoteSigner::follow_relays`, NIP-46
  `switch_relays`). It moves only if the signer answers there as the same user, and then saves the
  session through `session::Saving`, so that a sign-out cannot be undone by a late save. The signer's
  answer is untrusted: `signer/request.rs` keeps the first 8 usable `wss://` addresses.
- `RemoteSigner::check` asks the signer for a sign of life (NIP-46 `ping`). The app does this only
  while the Account panel is open, or after connecting if the signer ignores the question above. Some
  signers may ignore `ping` too: count silence as unreachable only if the signer has answered a check
  before, or none of its relays is connected.
- Never notify the user's phone for something they did not ask for. Diogel's relay does that for
  Symudol (`WAKE_A_PHONE` in `signer.rs`), so whatever Nodyn asks by itself uses `Reach::Quietly`,
  which leaves that relay out. Only signing in and Try again use `Reach::Everywhere`. Connecting
  uses every relay, so at launch `signer::restore` first looks for the signer quietly. That relay is
  not a default: it is used only if the signer names it.
- `nodyn-core`'s `reader` feature (reading from relays via `nostr-sdk`, and saving events
  via `nostr-sqlite`) is also enabled only by
  the app. The applet must link no Nostr crate: `cargo tree -p nodyn-applet -e normal` should
  show none. The reader needs only the public key, so reading works while the signer is offline.
- Sign out says everything it could not remove (`delete_session` in `app.rs`) and lets the user try
  again. Never show a relay's own words, such as why it refused: they are untrusted.
- Read only from the relays in the user's own relay list (NIP-65, kind 10002). There are no
  default relays. The relays used for sign-in are asked for that list and nothing else, unless
  they are in it. That stays so after the signer moves: `Session` keeps the two apart, and the relays
  it moved to are not asked for the list. The user chooses the relays for QR code sign-in
  (`nodyn_core::sign_in_relays`); the suggested ones are only a starting point and are never
  used until the user accepts them. A pasted `bunker://` link brings its own. Leave the SDK's gossip option off, because it connects to other relays.
- Other people's events (`About::FromPeople`) also come only from the relays in the user's
  list. Never contact the relays those people use.
- No `nostr`, `nostr-sdk` or `nostr-sqlite` type may appear in the public API of
  `nodyn_core::reader`, `nodyn_core::store`, `nodyn_core::profile`, `nodyn_core::picture`,
  `nodyn_core::notes` or `nodyn_core::follows`.
- Profiles are read-only: they are changed in the user's signer app. `Profile` leaves out
  `picture`, `banner` and `website`, so no view can load an address someone else chose. Never
  mark a NIP-05 identifier as verified.
- The only pictures Nodyn loads are profile pictures: the user's own, always, and other people's
  unless the user has turned them off (owner, 2026-12-31). Never a banner, or a picture in a note.
  `nodyn_core::reader` takes each address from that person's newest saved profile and gives the app
  only a finished `Picture`, never an address. Keep it so that no view can load one.
- A stranger chooses the host of their picture, and can learn from it the user's IP address and
  when they came into view. So `Reader::show_pictures_of` gets only the people whose avatars are on
  screen, and up to 10 rows after them (`App::people_on_screen`). Never pass it everyone in a list,
  as is done for profiles. The reader waits 250 ms before it contacts a host, so that scrolling past
  someone does not, and downloads 4 at a time.
- `nodyn_core::other_pictures` holds the switch. The reader keeps to it: it looks up no address but
  the user's own until the app calls `Reader::show_others_pictures(true)`. Turning it off deletes
  the saved copies. A setting that cannot be read counts as off.
- The reader decides which of these pictures the app keeps, up to 300 (`reader/others.rs`), and
  takes others back with `Update::OthersPicture`. The app only does as it says.
- One picture is opened at a time (`Network::opening`), because a large one takes 160 MB.
- Only `https` addresses are used, and only if every network address of the host is public.
  `Network` connects to the address it checked, and checks again after each redirect. Never look a
  name up twice, follow redirects automatically, or add a header that could identify the user. A
  download has limits on bytes, pixels and time. Only tests may change what `Network` allows.
- A picture's corners are rounded in the saved copy, because iced rounds pictures wrongly when it
  draws without a graphics card.
- The same address is downloaded from again only when the saved copy is 7 days old: the user's own
  when Nodyn starts, anyone else's when they are on screen. After a failure, only
  `Reader::reconnect` or the next start tries again.
- Text other people wrote goes through `nodyn_core::profile` (`Profile` or `note_text`) before it
  is shown. Changing `profile/avatar.rs` gives everyone a new avatar.
- Notes, the user's own and those in the feed, go through `nodyn_core::notes`, which splits a note
  into text, people, links and pictures. Text is cleaned first, then split, then shortened, so a
  cut never makes a different link. Links are found there, not with the Nostr library's finder, which can shorten
  an address into one that goes elsewhere. Only `http` and `https` count, the whole address is
  shown, and the address opened is the one shown.
- The user's follow list goes through `nodyn_core::follows`. The relay addresses in it are never
  contacted.
- The feed (`feed.rs` in the app) shows notes by the people in the user's follow list, never the
  user's own. Relays are asked for it only once the user has opened it in this sign-in. People are
  asked about 500 at a time, because many relays refuse a message over 128 KB, and at most two
  requests are in progress. Each group of 500 has its own place to page back from.
- Never say that the feed has everything: the people in it may write to relays that are not in the
  user's list.
- What Notes and Feed share is in `notes/note.rs`, `notes/paging.rs` and `views/note.rs`. Notes in
  the feed are numbered from `1 << 32`, so a number means one note in the whole window.
- Followers are found by `Reader::find_followers` (`reader/followers.rs`). Each follow list is tens
  of kilobytes, so it is reduced to its author, date, ID and whether the user is in it as soon as
  it arrives. Never pass on, save or show the rest of someone else's follow list. A relay is
  searched in full at most every 7 days and up to 5,000 lists; other searches ask only for changes.
- A list of followers is never known to be complete. Always say how many relays were checked, and
  never say that someone does not follow the user.
- `Followers::listing` keeps its order while the user may be looking at it. Only
  `Followers::arrange` sorts it.
- Profiles are asked for through `People::show`, one set of people for each `Place`, and at most
  four requests at a time, because relays limit them. Lists of people ask only for those near the
  view, then for every follower, because they are in order of name. A search or filter asks for
  everyone in the list.
- Never load a link or picture to show a note. `app.rs` opens one with `xdg-open` when the user
  presses it, and checks for `http` or `https` again there.
- Long lists use `widgets::long_list`, which draws only the rows near the view. Keep its `Scroll`
  in the app's state, so the place is kept while a panel covers the list.
- `Reader::request_saved` reads saved events and contacts no relay.
- Refresh and Try again call `Reader::reconnect` before asking. It replaces only the connections
  that have dropped or stopped answering, and looks for the relay list again only if there is none
  to use or nobody answered the last time. Everything else about reconnecting is left to the SDK.
- Nodyn checks again by itself when a relay that failed is back, at most once a minute
  (`Checking::is_due`). A relay that refused is not a reason to.
- `checking.rs` in the app knows how each check went, and `views/checking.rs` holds everything the
  window says about it and about reaching the signer. Take new wording from there, so no two places
  disagree. For the user's own notes only the relays the user writes to count, because no other is
  asked for them. The feed has a check of its own, for which every relay in the list counts.
  Never say "up to date" unless every one of them answered.
- `nodyn_core::store` keeps the user's events in
  `~/.local/share/io.threenine.Nodyn/accounts/<public key>/events.sqlite3`. Only the reader's
  recorder task opens it, and only `Accounts::remove_all_except` deletes it, after it is closed.
  `followers.sqlite3` beside it, with the same rules, says who follows the user.
  `checked` beside it holds the time of the last check that a relay answered, and `feed-checked`
  the same for the feed. `picture` holds the address and a small copy of the user's picture.
  `pictures.sqlite3` holds up to 64 MB of other people's, those shown last.
  It holds the user's own kinds 0, 1, 3, 5 and 10002, other people's kind 0, and kinds 1 and 5 by
  the people the user follows, and never a secret. Add a kind in `Database::keeps` only when a view needs it.
- Of the notes by followed people, only the newest 5,000 are kept (`FEED_NOTES`), and none by
  people the user no longer follows. `Database::tidy` removes the others.
- Nodyn applies deletions (NIP-09) itself, in `store/database.rs`. Leave `nostr-sqlite`'s own
  handling off: it lets a deleted note back in if the deletion arrived first.
- libcosmic is pinned by `rev` in the root `Cargo.toml`. Bump it in its own pull request, never
  with feature work. Commit `Cargo.lock`.
- The applet must not enable libcosmic's `wgpu` feature, so it renders with tiny-skia. Release
  builds build each binary on its own (`just build-release`) so workspace feature unification does
  not add it. Check with `cargo tree -p nodyn-applet -e features -i iced_renderer`: no `wgpu`
  feature should appear. (At the pinned rev libcosmic's `wayland` feature still compiles the
  `iced_wgpu` crate; that is upstream and expected.)
- App ID `io.threenine.Nodyn` (also the shared cosmic-config ID); applet ID
  `io.threenine.Nodyn.Applet`. Both live in `nodyn-core`.
- Before a pull request: `cargo fmt --all --check`, `just check` (or
  `cargo clippy --workspace --all-targets -- -D warnings`) and `cargo test --workspace`.

## Branches

Short-lived branches from `master` in worktrees beside the clone
(`~/code/threenine/nodyn/source-<branch-slug>/`). Pull requests into `master`; only the owner
merges.
