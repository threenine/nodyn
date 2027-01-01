use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cosmic::app::CosmicFlags;
use cosmic::cosmic_config::CosmicConfigEntry;
use cosmic::iced::core::image;
use cosmic::iced::futures::{Stream, StreamExt};
use cosmic::iced::task::Handle;
use cosmic::iced::widget::qr_code;
use cosmic::iced::{Alignment, Length, Size, Subscription};
use cosmic::prelude::*;
use cosmic::widget;
use nodyn_core::account::{AccountState, state_config};
use nodyn_core::notes::Link as WebLink;
use nodyn_core::other_pictures::OtherPictures;
use nodyn_core::picture::Picture;
use nodyn_core::profile::PersonKey;
use nodyn_core::reader::{
    self, About, Connection, Event, Reader, ReaderSettings, RelayState, Request, RequestId,
    Unavailable, Update,
};
use nodyn_core::session::{KeyringStore, Saving, Session, SessionStore};
use nodyn_core::sign_in_relays::SignInRelays;
use nodyn_core::signer::{
    self, AuthUrlCallback, Check, Followed, NostrConnectRequest, Reach, RemoteSigner, SignInError,
    SignedIn,
};
use nodyn_core::store::{Accounts, NotesOf};

use crate::checking::Checking;
use crate::feed::{self, Feed};
use crate::followers::Followers;
use crate::follows::Follows;
use crate::notes::{NoteNumber, Notes, RowKey, Tab};
use crate::people::{Filter, Latest, Listing, People, Place};
use crate::views::{self, Home, Known, Panel, PictureSwitch, RelayEditor, UserRelays, View};
use crate::widgets;

/// Launch flags. Later this will carry `--open <id>` from the applet.
#[derive(Debug, Clone, Default)]
pub struct Flags;

impl CosmicFlags for Flags {
    type SubCommand = String;
    type Args = Vec<String>;
}

/// Text typed into the bunker field. It may hold a connection secret, or a private key
/// pasted by mistake, so it never appears in `Debug` output.
#[derive(Clone, Default)]
pub struct Typed(pub String);

impl fmt::Debug for Typed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Typed(<redacted>)")
    }
}

enum Account {
    /// Loading the saved session and reconnecting at startup.
    Restoring,
    /// Deleting the session and saved events. A new sign-in waits for this, so its events
    /// are not deleted too.
    SigningOut,
    SignedOut,
    /// Waiting for the signer after a pasted `bunker://` link.
    WaitingForBunker,
    /// Showing a `nostrconnect://` QR code and waiting for a signer to scan it.
    WaitingForScan {
        uri: String,
        qr: Option<Box<qr_code::Data>>,
        /// The relays in the link.
        relays: SignInRelays,
    },
    /// Signed in. The user comes from the saved session, so it shows even while
    /// the signer cannot be reached.
    SignedIn {
        user: PersonKey,
        link: Link,
        /// What to read. From the session, so reading does not wait for the signer.
        /// `None` if the saved session is unreadable, which reconnecting reports.
        reader: Option<ReaderSettings>,
    },
}

/// The connection to the signer while signed in.
pub enum Link {
    Connected(RemoteSigner),
    /// The signer has stopped answering. Kept, because it may answer again.
    Silent {
        signer: RemoteSigner,
        /// Whether the user has asked to try again and is waiting.
        retrying: bool,
    },
    /// Connecting from the saved session.
    Reconnecting {
        /// Whether that has failed before, and the user has asked to try again.
        again: bool,
    },
    /// The signer did not answer: reading still works, signing does not.
    Offline,
    /// The signer answered but refused, for example because the user removed Nodyn
    /// there. The session is kept until the user tries again or signs in again.
    Refused,
}

impl Link {
    /// The state after a reconnect fails with an error that does not end the session.
    fn after_failure(error: &SignInError) -> Self {
        match error {
            SignInError::Rejected(_) => Self::Refused,
            _ => Self::Offline,
        }
    }

    /// The connection, even if the signer has stopped answering.
    fn signer(&self) -> Option<&RemoteSigner> {
        match self {
            Self::Connected(signer) | Self::Silent { signer, .. } => Some(signer),
            Self::Reconnecting { .. } | Self::Offline | Self::Refused => None,
        }
    }

    /// The state after a check of this signer.
    fn checked(signer: RemoteSigner, reachable: bool) -> Self {
        if reachable {
            Self::Connected(signer)
        } else {
            Self::Silent {
                signer,
                retrying: false,
            }
        }
    }
}

/// Checks of whether the signer still answers, on one connection to it.
#[derive(Default)]
struct Checks {
    /// Aborts the check in progress, or the question which relays to use. Only one runs at a time.
    running: Option<Handle>,
    /// Whether it has ever answered one. Signers may ignore them, and then silence says nothing.
    has_answered: bool,
}

impl Checks {
    /// Whether the signer can be reached, given the result of the latest check.
    fn finished(&mut self, check: Check) -> bool {
        self.running = None;
        match check {
            Check::Answered => {
                self.has_answered = true;
                true
            }
            Check::Silent { relay_connected } => relay_connected && !self.has_answered,
        }
    }
}

/// Tells the reader for one sign-in from the reader for another, so a late update from
/// an earlier one is ignored.
type SignInNumber = u64;

/// What the reader has reported since the user signed in.
#[derive(Default)]
struct Reading {
    sign_in: SignInNumber,
    reader: Option<Reader>,
    /// Why there are no relays, if that is known.
    unavailable: Option<Unavailable>,
    relays: Vec<RelayState>,
    /// Requests for the user's own events. Requests about other people are kept apart, in
    /// `people`, so a slow one never holds up a refresh.
    checking: Checking,
    /// The user's own. Made once, because the renderer knows it by its handle.
    picture: Option<image::Handle>,
    /// Whose pictures the reader was last asked for.
    shown: Vec<PersonKey>,
    people: People,
    notes: Notes,
    feed: Feed,
    follows: Follows,
    followers: Followers,
}

impl Reading {
    /// Forgets the last sign-in's reader and ignores anything it still sends. `user` is who is
    /// signed in now.
    fn reset(&mut self, user: Option<PersonKey>) {
        *self = Self {
            sign_in: self.sign_in + 1,
            notes: user.map(Notes::new).unwrap_or_default(),
            feed: user.map(Feed::new).unwrap_or_default(),
            follows: user.map(Follows::new).unwrap_or_default(),
            ..Self::default()
        };
    }

    fn update(&mut self, sign_in: SignInNumber, update: Update) {
        if sign_in != self.sign_in {
            return;
        }
        match update {
            Update::Started(reader) => {
                self.notes.start(&reader);
                self.reader = Some(reader);
                self.ask_again();
            }
            Update::Picture(picture) => {
                self.picture = picture.as_ref().map(handle);
            }
            Update::OthersPicture { people, picture } => {
                let picture = picture.as_ref().map(handle);
                self.people.set_picture(people, picture.as_ref());
            }
            Update::LastChecked(NotesOf::User, time) => self.checking.checked_before(time),
            Update::LastChecked(NotesOf::Followed, time) => self.feed.checking.checked_before(time),
            Update::Unavailable(reason) => {
                self.unavailable = Some(reason);
                self.checking.unavailable(reason);
                self.feed.checking.unavailable(reason);
                self.follows.unavailable(reason);
                self.followers.unavailable(Some(reason));
                self.relays.clear();
            }
            Update::Relays(relays) => {
                // The first time, the requests made at the start are still waiting for these.
                let changed = !self.relays.is_empty();
                self.unavailable = None;
                self.relays = relays;
                self.followers.unavailable(None);
                if changed {
                    self.ask_again();
                    self.feed.relays_changed(self.reader.as_ref());
                }
            }
            Update::Relay(mut state) => {
                if let Some(relay) = self.relays.iter_mut().find(|r| r.address == state.address) {
                    // A relay that dropped is retried every few seconds. That is no news until
                    // it works.
                    if relay.connection == Connection::Disconnected
                        && state.connection == Connection::Connecting
                    {
                        state.connection = Connection::Disconnected;
                    }
                    if relay.connection != Connection::Connected
                        && state.connection == Connection::Connected
                    {
                        self.checking.connected(&state.address);
                        self.feed.checking.connected(&state.address);
                    }
                    *relay = state;
                }
            }
            Update::Finished(request) => self.finished(request),
            Update::Saved { request, events } => {
                self.checking.saved(request, &events);
                self.feed.checking.saved(request, &events);
                self.add(request, &events);
                self.name_people();
                // They come one after another when Nodyn starts, before the user has looked.
                if !events.is_empty() {
                    self.arrange_followers();
                }
            }
            Update::Event { request, event } => self.add(request, std::slice::from_ref(&*event)),
            Update::Deleted(events) => {
                self.people.delete(&events);
                self.notes.delete(&events);
                self.feed.delete(&events);
                if self.follows.delete(&events) {
                    self.follows_changed();
                }
                self.follows.listing.changed();
                self.followers.listing.changed();
                self.followers.untidy();
            }
            Update::Answered {
                request,
                relay,
                result,
                oldest,
            } => {
                self.checking.answered(request, relay.clone(), &result);
                self.feed.answered(request, relay, &result, oldest);
                self.people.answered(request, result.is_ok());
                self.follows.answered(request, result.is_ok());
                self.notes.answered(request, &result, oldest);
            }
            Update::Followers { people, .. } => {
                let is_first = self.followers.all().is_empty();
                self.followers.add(&people);
                let all = self.followers.all().clone();
                self.follows.listing.mark(Some(all));
                self.show_people();
                if is_first {
                    self.arrange_followers();
                }
            }
            Update::FollowerSearch { request, search } => self.followers.progress(request, search),
        }
        self.check_if_due();
    }

    /// Every relay has finished with a request.
    fn finished(&mut self, request: RequestId) {
        let checked = self
            .checking
            .finished(request, &self.relays, self.unavailable);
        if let (Some(time), Some(reader)) = (checked, &self.reader) {
            reader.save_checked(NotesOf::User, time);
        }
        let reader = self.reader.as_ref();
        let checked = self
            .feed
            .finished(request, &self.relays, self.unavailable, reader);
        if let (Some(time), Some(reader)) = (checked, reader) {
            reader.save_checked(NotesOf::Followed, time);
        }
        self.people.finished(request, self.reader.as_ref());
        self.follows.finished(request);
        self.notes.finished(request, self.reader.as_ref());
        self.name_people();
        // A name may be the last that was awaited.
        if self.followers.finished(request) || !self.people.is_looking() {
            self.arrange_followers();
        }
    }

    fn add(&mut self, request: RequestId, events: &[Event]) {
        for event in events {
            self.people.add(request, event);
        }
        if events.iter().any(|event| event.kind == 0) {
            self.followers.untidy();
        }
        self.notes.add(events);
        self.feed.add(events);
        // A search finds people by name.
        if self.notes.is_searching() {
            self.notes.changed();
        }
        for listing in [&mut self.follows.listing, &mut self.followers.listing] {
            if listing.is_searching() {
                listing.changed();
            }
        }
        if self.follows.add(events) {
            self.follows_changed();
            self.show_people();
        }
    }

    /// The user's follow list is another one now.
    fn follows_changed(&mut self) {
        self.followers.listing.mark(self.follows.people().cloned());
        self.feed
            .follow(self.follows.people(), self.reader.as_ref());
        self.followers.untidy();
    }

    /// Puts followers in order if nobody would notice.
    fn arrange_followers(&mut self) {
        self.followers.arrange_unseen(&self.follows, &self.people);
    }

    /// The list of people that a view shows.
    fn listing(&mut self, view: View) -> &mut Listing {
        match view {
            View::Followers => &mut self.followers.listing,
            View::Feed | View::Notes | View::Following => &mut self.follows.listing,
        }
    }

    /// Asks for the profiles that the lists of people need, once each.
    fn show_people(&mut self) {
        let reader = self.reader.as_ref();
        let (follows, followers) = (&self.follows.listing, &self.followers.listing);
        for (place, needed) in [
            (
                Place::SidePanel,
                [follows.needed_beside(), followers.needed_beside()].concat(),
            ),
            (Place::List, [follows.needed(), followers.needed()].concat()),
            (Place::Followers, followers.everyone().to_vec()),
        ] {
            self.people.show(reader, place, needed);
        }
    }

    /// The user has searched or filtered a list, so everyone in it moves anyway.
    fn list_changed(&mut self) {
        self.followers.arrange(&self.follows, &self.people);
        self.show_people();
    }

    /// Asks for the profiles of everyone the notes name, once each. The feed has too many people
    /// for that, so there it is only those near the view.
    fn name_people(&mut self) {
        let reader = self.reader.as_ref();
        self.people.show(reader, Place::Notes, self.notes.people());
        if self.feed.is_open() {
            self.people
                .show(reader, Place::Feed, self.feed.people_near());
        }
    }

    /// Asks for the newest of everything.
    fn ask_again(&mut self) {
        if let Some(reader) = &self.reader {
            let [newest, deletions] = request_newest(reader);
            self.follows.asked(newest);
            let notes = self.notes.refresh(reader);
            self.checking.start(notes, [newest, deletions]);
            self.people.refresh(reader);
            // Not one of the unfinished, because it can take minutes.
            self.followers.ask(reader);
        }
    }

    /// Asks for the newest events again, unless the last requests are still being answered. Tries
    /// again to reach any relay, or to find the relay list, if that did not work before.
    fn refresh(&mut self) {
        let Some(reader) = &self.reader else { return };
        let notes = !self.checking.is_running();
        let feed = self.feed.is_open() && !self.feed.checking.is_running();
        if !notes && !feed {
            return;
        }
        reader.reconnect();
        // It is being looked for again.
        self.unavailable = None;
        if feed {
            self.feed.refresh(self.reader.as_ref());
        }
        if notes {
            self.ask_again();
        }
    }

    /// Checks without being asked if a relay that failed is back.
    fn check_if_due(&mut self) {
        let now = Instant::now();
        // Both, so that neither is left to do the same again just after.
        let (notes, feed) = (self.checking.is_due(now), self.feed.checking.is_due(now));
        if notes || feed {
            self.refresh();
        }
    }
}

/// A picture as the renderer takes it. It knows each by its handle, so make one only once.
fn handle(picture: &Picture) -> image::Handle {
    let side = picture.side();
    image::Handle::from_rgba(side, side, picture.pixels().to_vec())
}

/// With `NODYN_TIMING` set, prints how long after launch saved events arrived, to check the
/// startup target (under one second).
fn log_timing(events: usize) {
    if std::env::var_os("NODYN_TIMING").is_some() {
        let elapsed = crate::LAUNCHED.elapsed().as_millis();
        eprintln!("nodyn: {events} saved events after {elapsed} ms");
    }
}

/// Asks for the user's own newest events, apart from notes: profile, follow list and relay
/// list, then deletions. Separately, so many of one kind cannot crowd out another.
fn request_newest(reader: &Reader) -> [Option<RequestId>; 2] {
    // `None` means reading has stopped, which ends the subscription too.
    [(vec![0, 3, 10002], 10), (vec![5], 500)].map(|(kinds, limit)| {
        reader.request(Request {
            about: About::FromUser,
            kinds,
            limit,
            until: None,
        })
    })
}

/// Runs the reader for one sign-in. iced drops the stream when the subscription ends,
/// which closes every relay connection and the saved events.
fn read_relays(
    (sign_in, settings, accounts): &(SignInNumber, ReaderSettings, Accounts),
) -> impl Stream<Item = Message> + use<> {
    let sign_in = *sign_in;
    reader::read(settings.clone(), accounts.clone())
        .map(move |update| Message::Reading(sign_in, update))
}

/// What the app found in the keyring at startup.
#[derive(Debug, Clone)]
pub enum Loaded {
    NoSession,
    Session {
        user: PersonKey,
        session: Session,
    },
    /// The session cannot be used and has been deleted, with any saved events.
    Discarded(SignInError),
    KeyringFailed(SignInError),
}

/// Tells one sign-in or reconnect attempt from another, so a result that arrives
/// after the user has moved on (Cancel, Sign out, a newer attempt) is ignored.
type Attempt = u64;

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Loaded),
    BunkerInput(Typed),
    ToggleBunkerVisible,
    ConnectBunker,
    ShowQrCode,
    EditRelays,
    RelayInput(Typed),
    AddRelay,
    RemoveRelay(usize),
    SaveRelays,
    CancelRelays,
    CopyUri,
    /// Copies the whole `npub`.
    CopyNpub(PersonKey),
    Cancel,
    SignInFinished(Attempt, Result<SignedIn, SignInError>),
    /// Tries again to reach the signer.
    Retry,
    /// Tries again to reach both the signer and the relays.
    RetryAll,
    Reconnected(Attempt, Result<RemoteSigner, SignInError>),
    /// Whether the signer from an attempt still answers.
    Checked(Attempt, Check),
    /// Whether the signer from an attempt has moved to other relays.
    Followed(Attempt, Followed),
    SignOut,
    /// Holds what could not be deleted, for the user.
    SignedOut(Result<(), String>),
    /// Tries again to delete what a sign out left behind.
    DeleteAgain,
    DismissLeftBehind,
    Reading(SignInNumber, Update),
    DismissError,
    Show(View),
    Refresh,
    OpenAccount,
    /// Opens someone's profile. Focus returns to the given widget when it closes.
    OpenProfile(PersonKey, widget::Id),
    /// The same, from a mention in a note.
    OpenMention(PersonKey, widget::Id, NoteNumber),
    ShowTab(Tab),
    SearchNotes(String),
    /// The last row of the notes in view.
    NotesSeen(usize),
    /// The rows of the feed in view.
    FeedSeen(Range<usize>),
    ShowAll(NoteNumber),
    SearchPeople(View, String),
    FilterPeople(View, Filter),
    /// The rows of a full list of people in view.
    PeopleSeen(View, Range<usize>),
    /// The same, for the panel beside the notes.
    PeopleSeenBeside(View, Range<usize>),
    /// The size of everything below the header.
    Resized(Size),
    /// Whether to show other people's pictures.
    ShowPictures(bool),
    /// Whether the pointer is over a list of followers.
    PointAtFollowers(bool),
    CopyNote(NoteNumber),
    /// Opens a link from a note in the browser.
    OpenLink(WebLink),
    /// Another minute has passed, so it may be another day.
    Minute,
    ClosePanel,
}

pub struct App {
    core: cosmic::Core,
    account: Account,
    bunker_input: Typed,
    bunker_visible: bool,
    /// Where a signer answers a QR code. `None` until the user has chosen.
    sign_in_relays: Option<SignInRelays>,
    /// Open while the user chooses their sign-in relays.
    relay_editor: Option<RelayEditor>,
    error: Option<String>,
    /// What the last sign out could not delete, for the user. Only while nobody is signed in.
    left_behind: Option<String>,
    /// Aborts the sign-in or reconnect in progress.
    pending: Option<Handle>,
    /// The current attempt. Results from any other attempt are stale.
    attempt: Attempt,
    checks: Checks,
    saving: Saving,
    reading: Reading,
    home: Home,
    /// What opened the panel. Focus returns there when it closes.
    opener: Option<widget::Id>,
    /// Who was selected because they were first, and not by the user.
    selected_first: Option<PersonKey>,
    /// The note that what opened the panel is in.
    opener_note: Option<NoteNumber>,
    /// Where events are saved.
    accounts: Accounts,
    /// Whether the window has room for a right column.
    is_wide: bool,
    /// Whether other people's pictures are shown.
    shows_pictures: bool,
    /// Where that is saved.
    picture_setting: OtherPictures,
    /// Why the last change to it was not saved.
    unsaved_pictures: Option<String>,
}

impl cosmic::Application for App {
    type Executor = cosmic::executor::Default;
    type Flags = Flags;
    type Message = Message;

    const APP_ID: &'static str = nodyn_core::APP_ID;

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(mut core: cosmic::Core, _flags: Flags) -> (Self, Task<cosmic::Action<Message>>) {
        // There is no navigation bar. Unless libcosmic knows that, it leaves out the space on
        // the left of the content.
        core.nav_bar_set_toggled(false);
        let title = core.set_title(None, nodyn_core::NAME.to_string());
        let accounts = Accounts::in_data_folder();
        let load = cosmic::task::future({
            let accounts = accounts.clone();
            async move { Message::Loaded(load_session(&accounts).await) }
        });
        let sign_in_relays = SignInRelays::load();
        // Ask the first time Nodyn runs, before anything uses a relay.
        let relay_editor = sign_in_relays.is_none().then(RelayEditor::first_time);
        let picture_setting = OtherPictures::in_settings();
        let app = Self {
            core,
            account: Account::Restoring,
            bunker_input: Typed::default(),
            bunker_visible: false,
            sign_in_relays,
            relay_editor,
            error: None,
            left_behind: None,
            pending: None,
            attempt: 0,
            checks: Checks::default(),
            saving: Saving::default(),
            reading: Reading::default(),
            home: Home::default(),
            opener: None,
            selected_first: None,
            opener_note: None,
            accounts,
            is_wide: false,
            shows_pictures: picture_setting.are_shown(),
            picture_setting,
            unsaved_pictures: None,
        };
        (app, Task::batch([title, crate::theme::load_fonts(), load]))
    }

    /// Reads from the user's relays while they are signed in.
    fn subscription(&self) -> Subscription<Message> {
        let Account::SignedIn { .. } = &self.account else {
            return Subscription::none();
        };
        let minutes = cosmic::iced::time::every(Duration::from_mins(1)).map(|_| Message::Minute);
        let reading = match &self.account {
            Account::SignedIn {
                reader: Some(settings),
                ..
            } => Subscription::run_with(
                (
                    self.reading.sign_in,
                    settings.clone(),
                    self.accounts.clone(),
                ),
                read_relays,
            ),
            _ => Subscription::none(),
        };
        Subscription::batch([minutes, reading])
    }

    /// Keeps the threenine theme when the user switches COSMIC between light and dark.
    fn system_theme_mode_update(
        &mut self,
        _keys: &[&'static str],
        mode: &cosmic::cosmic_theme::ThemeMode,
    ) -> Task<cosmic::Action<Message>> {
        cosmic::command::set_theme(crate::theme::brand(mode.is_dark))
    }

    fn on_escape(&mut self) -> Task<cosmic::Action<Message>> {
        self.close_panel()
    }

    fn view(&self) -> Element<'_, Message> {
        let content = match &self.account {
            Account::Restoring => views::waiting("Loading your sign-in…", None),
            Account::SigningOut => views::waiting("Signing out…", None),
            Account::SignedOut => match &self.relay_editor {
                Some(editor) => views::relays(editor),
                None => views::sign_in(&self.bunker_input, self.bunker_visible),
            },
            Account::WaitingForBunker => views::waiting(
                "Waiting for your signer. Approve the connection there if it asks.",
                Some(Message::Cancel),
            ),
            Account::WaitingForScan { qr, relays, .. } => views::scan(qr.as_deref(), relays),
            Account::SignedIn { user, link, .. } => {
                let Reading {
                    picture,
                    people,
                    notes,
                    feed,
                    follows,
                    followers,
                    relays,
                    unavailable,
                    checking,
                    ..
                } = &self.reading;
                let known = Known {
                    picture: picture.as_ref(),
                    people,
                    notes,
                    feed,
                    follows,
                    followers,
                    relays: UserRelays {
                        listed: relays,
                        unavailable: *unavailable,
                    },
                    checking,
                    pictures: PictureSwitch {
                        on: self.shows_pictures,
                        unsaved: self.unsaved_pictures.as_deref(),
                    },
                };
                return views::home(self.home, *user, link, known, self.error.as_deref());
            }
        };

        let mut column = widget::Column::new().spacing(16).max_width(480);
        if let Some(error) = &self.error {
            column = column.push(widget::warning(error.as_str()).on_close(Message::DismissError));
        }
        if let (Account::SignedOut, Some(what)) = (&self.account, &self.left_behind) {
            column = column.push(views::left_behind(what));
        }
        column = column.push(content);

        // A long relay list does not fit a small window.
        let content = widget::container(column)
            .width(Length::Fill)
            .padding(24)
            .align_x(Alignment::Center);
        widget::container(widget::scrollable(content))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .into()
    }

    fn update(&mut self, message: Message) -> Task<cosmic::Action<Message>> {
        // Thousands of these can come one after another, and something else always follows.
        let is_one_of_many = matches!(message, Message::Reading(_, Update::Event { .. }));
        let task = self.handle(message);
        if !is_one_of_many {
            self.show_pictures();
        }
        task
    }
}

/// Someone's row in the Followers panel.
fn follower_row(person: PersonKey) -> widget::Id {
    views::panel_row_id(View::Followers, person)
}

impl App {
    // One flat match reads better than one split to be shorter.
    #[allow(clippy::too_many_lines)]
    fn handle(&mut self, message: Message) -> Task<cosmic::Action<Message>> {
        match message {
            Message::Loaded(loaded) => return self.loaded(loaded),
            Message::BunkerInput(text) => self.bunker_input = text,
            Message::ToggleBunkerVisible => self.bunker_visible = !self.bunker_visible,
            Message::ConnectBunker => return self.connect_bunker(),
            Message::ShowQrCode => return self.show_qr_code(),
            Message::EditRelays => {
                self.relay_editor = Some(match &self.sign_in_relays {
                    Some(relays) => RelayEditor::change(relays.clone()),
                    None => RelayEditor::first_time(),
                });
            }
            Message::RelayInput(text) => {
                if let Some(editor) = &mut self.relay_editor {
                    editor.input = text;
                    editor.error = None;
                }
            }
            Message::AddRelay => {
                if let Some(editor) = &mut self.relay_editor {
                    editor.add_typed();
                }
            }
            Message::RemoveRelay(index) => {
                if let Some(editor) = &mut self.relay_editor {
                    editor.relays.remove(index);
                    editor.error = None;
                }
            }
            Message::SaveRelays => self.save_relays(),
            Message::CancelRelays => {
                // The first time, there is nothing to go back to.
                if self.sign_in_relays.is_some() {
                    self.relay_editor = None;
                }
            }
            Message::CopyUri => {
                if let Account::WaitingForScan { uri, .. } = &self.account {
                    return cosmic::iced::clipboard::write(uri.clone());
                }
            }
            Message::CopyNpub(person) => {
                self.home.copied = true;
                return cosmic::iced::clipboard::write(person.npub());
            }
            Message::Cancel => {
                if self.is_waiting() {
                    self.stop_pending();
                    self.account = Account::SignedOut;
                }
            }
            Message::SignInFinished(attempt, result) => {
                return self.sign_in_finished(attempt, result);
            }
            Message::Retry => return self.retry(),
            Message::RetryAll => {
                self.reading.refresh();
                return self.retry();
            }
            Message::Reconnected(attempt, result) => return self.reconnected(attempt, result),
            Message::Checked(attempt, check) => self.checked(attempt, check),
            Message::Followed(attempt, followed) => return self.followed(attempt, followed),
            Message::SignOut => return self.sign_out(),
            Message::SignedOut(result) => {
                self.account = Account::SignedOut;
                self.left_behind = result.err();
            }
            Message::DeleteAgain => {
                // Never while someone is signing in, or it would delete their session.
                if matches!(self.account, Account::SignedOut) && self.left_behind.is_some() {
                    return self.end_session(None);
                }
            }
            Message::DismissLeftBehind => self.left_behind = None,
            Message::Reading(sign_in, update) => {
                if let Update::Saved { events, .. } = &update {
                    log_timing(events.len());
                }
                let has_started = matches!(update, Update::Started(_));
                self.reading.update(sign_in, update);
                if has_started && let Some(reader) = &self.reading.reader {
                    reader.show_others_pictures(self.shows_pictures);
                }
                self.select_first();
            }
            Message::DismissError => self.error = None,
            Message::Show(view) => {
                self.reading.people.close();
                self.home = Home {
                    view,
                    ..Home::default()
                };
                // Leaving the list ends its search too, which needs everyone's profile.
                let reading = &mut self.reading;
                reading.follows.listing.open();
                reading.followers.listing.open();
                if view.lists_people() {
                    reading.listing(view).about_to_show();
                }
                if view == View::Feed {
                    reading.feed.open(reading.reader.as_ref());
                    reading.name_people();
                }
                reading.followers.is_pointed_at = false;
                reading.followers.arrange(&reading.follows, &reading.people);
                reading.show_people();
                self.select_first();
            }
            Message::Refresh => self.reading.refresh(),
            Message::OpenAccount => {
                self.close_profile();
                self.open_panel(Panel::Account, widgets::account_button());
                return self.check_quietly();
            }
            Message::OpenProfile(person, opener) => {
                self.open_profile(person, opener);
            }
            Message::OpenMention(person, opener, note) => {
                self.open_profile(person, opener);
                self.opener_note = Some(note);
            }
            Message::ShowTab(tab) => {
                let Reading {
                    reader,
                    notes,
                    feed,
                    ..
                } = &mut self.reading;
                if self.home.view == View::Feed {
                    feed.show(tab, reader.as_ref());
                    self.reading.name_people();
                } else {
                    notes.show(tab);
                    notes.seen(0, reader.as_ref());
                }
            }
            Message::SearchNotes(query) => self.reading.notes.search(query),
            Message::NotesSeen(row) => {
                let Reading { reader, notes, .. } = &mut self.reading;
                notes.seen(row, reader.as_ref());
            }
            Message::FeedSeen(rows) => {
                let Reading { reader, feed, .. } = &mut self.reading;
                feed.seen(rows, reader.as_ref());
                self.reading.name_people();
            }
            // Only one of them has a note with this number.
            Message::ShowAll(note) => {
                self.reading.notes.show_all(note);
                self.reading.feed.show_all(note);
            }
            Message::SearchPeople(view, query) => {
                self.reading.listing(view).search(query);
                self.reading.list_changed();
            }
            Message::FilterPeople(view, filter) => {
                self.reading.listing(view).show(filter);
                self.reading.list_changed();
            }
            Message::PeopleSeen(view, rows) => {
                self.reading.listing(view).seen(rows);
                self.reading.show_people();
            }
            Message::PeopleSeenBeside(view, rows) => {
                self.reading.listing(view).seen_beside(rows);
                self.reading.show_people();
            }
            Message::PointAtFollowers(is_pointed_at) => {
                self.reading.followers.is_pointed_at = is_pointed_at;
            }
            Message::CopyNote(note) => {
                let Reading { notes, feed, .. } = &mut self.reading;
                if let Some(text) = notes.copy(note).or_else(|| feed.copy(note)) {
                    return cosmic::iced::clipboard::write(text);
                }
            }
            Message::OpenLink(link) => open_link(link.address()),
            // The time zone may have changed too.
            Message::Minute => {
                self.reading.notes.changed();
                self.reading.feed.changed();
                self.reading.check_if_due();
                if self.home.panel == Some(Panel::Account) {
                    return self.check_quietly();
                }
            }
            Message::ClosePanel => return self.close_panel(),
            Message::Resized(size) => self.is_wide = size.width >= views::WIDE,
            Message::ShowPictures(shown) => {
                self.shows_pictures = shown;
                if let Some(reader) = &self.reading.reader {
                    reader.show_others_pictures(shown);
                }
                let saved = self.picture_setting.save(shown);
                self.unsaved_pictures = saved.err().map(|error| error.to_string());
            }
        }
        Task::none()
    }

    /// Asks for pictures of the people on screen, if they are others than before.
    fn show_pictures(&mut self) {
        let Account::SignedIn { user, .. } = &self.account else {
            return;
        };
        let mut shown = self.people_on_screen();
        // The user's own comes without asking.
        shown.retain(|person| person != user);
        let mut seen = HashSet::new();
        shown.retain(|person| seen.insert(*person));
        if let Some(reader) = &self.reading.reader
            && shown != self.reading.shown
        {
            reader.show_pictures_of(shown.clone());
            self.reading.shown = shown;
        }
    }

    /// Everyone whose avatar is in view or a few rows below, the most prominent first. Not those
    /// who are only named, for example in a note.
    fn people_on_screen(&self) -> Vec<PersonKey> {
        let Reading {
            people,
            feed,
            follows,
            followers,
            ..
        } = &self.reading;
        let Home {
            view,
            panel,
            selected,
            ..
        } = self.home;
        let mut shown = Vec::new();
        // As in `views::home`: the panel covers the right column, or everything in a narrow window.
        let selected = selected.filter(|_| self.is_wide);
        shown.extend(match panel {
            Some(Panel::Account) => None,
            Some(Panel::Profile(person)) => selected.or(Some(person)),
            None => selected,
        });
        if self.is_wide || panel.is_none() {
            match view {
                View::Notes => {}
                View::Feed => shown.extend(feed.authors_in_view()),
                View::Following => shown.extend(follows.listing.in_view(people)),
                View::Followers => shown.extend(followers.listing.in_view(people)),
            }
        }
        if self.is_wide && panel.is_none() && selected.is_none() {
            shown.extend(follows.listing.in_view_beside());
            shown.extend(followers.listing.in_view_beside());
        }
        shown
    }

    fn open_profile(&mut self, person: PersonKey, opener: widget::Id) {
        let Reading { reader, people, .. } = &mut self.reading;
        // Already open beside the list, unless its relays could not be reached.
        let is_open = self.home.selected == Some(person) && people.latest() != Latest::Unreachable;
        if !is_open {
            people.open(reader.as_ref(), person);
        }
        self.selected_first = None;
        if self.home.view.lists_people() {
            self.home.selected = Some(person);
        }
        self.open_panel(Panel::Profile(person), opener);
    }

    /// Selects the first person when a list is open and nobody is selected yet, even if the
    /// window is too narrow to show their profile beside it.
    fn select_first(&mut self) {
        let Reading {
            reader,
            people,
            follows,
            followers,
            ..
        } = &mut self.reading;
        let listing = match self.home.view {
            View::Feed | View::Notes => return,
            View::Following => &follows.listing,
            View::Followers => &followers.listing,
        };
        let Some(first) = listing.everyone().first().copied() else {
            return;
        };
        // Followers may have been put in order since.
        let is_stale = self.home.view == View::Followers
            && self.home.panel.is_none()
            && self.home.selected == self.selected_first
            && self.home.selected != Some(first)
            && listing.is_at_top();
        if self.home.selected.is_none() || is_stale {
            self.home.selected = Some(first);
            self.selected_first = Some(first);
            people.open(reader.as_ref(), first);
        }
    }

    /// Forgets the open profile's latest note, unless it still shows beside a list.
    fn close_profile(&mut self) {
        if self.home.selected.is_none() {
            self.reading.people.close();
        }
    }

    fn open_panel(&mut self, panel: Panel, opener: widget::Id) {
        self.home.panel = Some(panel);
        self.home.copied = false;
        self.opener = Some(opener);
        self.opener_note = None;
        self.reading.followers.is_pointed_at = false;
    }

    /// Closes the open panel, if any, and puts keyboard focus back on what opened it.
    fn close_panel(&mut self) -> Task<cosmic::Action<Message>> {
        self.close_profile();
        self.home.copied = false;
        self.reading.followers.is_pointed_at = false;
        let Reading {
            notes,
            feed,
            follows,
            followers,
            ..
        } = &self.reading;
        let in_note = self.opener_note.take();
        let list = match self.home.view {
            View::Feed => views::feed_list_id(),
            View::Notes => views::notes_list_id(),
            View::Following | View::Followers => views::people_list_id(),
        };
        // Focus can only return to a row that is in view.
        match (in_note, self.home.panel) {
            (Some(note), _) if self.home.view == View::Feed => {
                feed.scroll.reveal(feed::RowKey::Note(note));
            }
            (Some(note), _) => notes.scroll.reveal(RowKey::Note(note)),
            (None, Some(Panel::Profile(person))) => match self.home.view {
                View::Following => follows.listing.scroll.reveal(person),
                View::Followers => followers.listing.scroll.reveal(person),
                // The same person can be in both panels.
                View::Feed | View::Notes if self.opener == Some(follower_row(person)) => {
                    followers.listing.scroll_beside.reveal(person);
                }
                View::Feed | View::Notes => follows.listing.scroll_beside.reveal(person),
            },
            _ => {}
        }
        match (self.home.panel.take(), self.opener.take()) {
            // The note it was in may have been deleted meanwhile.
            (Some(_), Some(opener)) => widgets::focus_or(opener, list),
            _ => Task::none(),
        }
    }

    fn loaded(&mut self, loaded: Loaded) -> Task<cosmic::Action<Message>> {
        match loaded {
            Loaded::NoSession => self.sign_out_locally(None),
            Loaded::Session { user, session } => {
                // Show the account straight away and reconnect behind it, so an
                // offline signer does not hold up the app.
                self.signed_in(user, Link::Reconnecting { again: false }, &session);
                return self.reconnect(Some(session), Reach::Quietly);
            }
            Loaded::Discarded(error) | Loaded::KeyringFailed(error) => {
                self.sign_out_locally(Some(error));
            }
        }
        Task::none()
    }

    /// Shows the account, starts reading and tells the applet.
    fn signed_in(&mut self, user: PersonKey, link: Link, session: &Session) {
        if let Err(error) = publish_account(Some(user.npub())) {
            eprintln!("nodyn: could not save the account state: {error}");
        }
        self.show_home(user, link, session.reader_settings());
    }

    /// Shows the main window as it is after every sign-in, and starts reading.
    fn show_home(&mut self, user: PersonKey, link: Link, reader: Option<ReaderSettings>) {
        self.reading.reset(Some(user));
        self.home = Home::default();
        self.opener = None;
        self.opener_note = None;
        self.account = Account::SignedIn { user, link, reader };
    }

    fn sign_out(&mut self) -> Task<cosmic::Action<Message>> {
        self.stop_pending();
        // A reconnect error means nothing on the sign-in page.
        self.error = None;
        let signer = match std::mem::replace(&mut self.account, Account::SigningOut) {
            Account::SignedIn { link, .. } => link.signer().cloned(),
            _ => None,
        };
        self.end_session(signer)
    }

    /// Stops reading, then deletes the saved events and the session. The sign-in page shows
    /// when that is done.
    fn end_session(&mut self, signer: Option<RemoteSigner>) -> Task<cosmic::Action<Message>> {
        // Ends the subscription, so the reader closes the saved events.
        self.account = Account::SigningOut;
        self.reading.reset(None);
        self.left_behind = None;
        let accounts = self.accounts.clone();
        let saved = self.saving.end();
        cosmic::task::future(async move {
            let applet = publish_account(None);
            if let Some(signer) = signer {
                signer.shutdown().await;
            }
            saved.await;
            Message::SignedOut(delete_session(&accounts, &KeyringStore, applet).await)
        })
    }

    /// Shows the sign-in page, with an optional error, and tells the applet.
    fn sign_out_locally(&mut self, error: Option<SignInError>) {
        if let Some(error) = error {
            self.error = Some(error.to_string());
        }
        self.account = Account::SignedOut;
        self.reading.reset(None);
        if let Err(error) = publish_account(None) {
            eprintln!("nodyn: could not clear the account state: {error}");
        }
    }

    fn is_waiting(&self) -> bool {
        matches!(
            self.account,
            Account::WaitingForBunker | Account::WaitingForScan { .. }
        )
    }

    /// Aborts the attempt in progress and makes any result it still sends stale.
    fn stop_pending(&mut self) {
        if let Some(handle) = self.pending.take() {
            handle.abort();
        }
        if let Some(handle) = self.checks.running.take() {
            handle.abort();
        }
        self.checks = Checks::default();
        self.attempt += 1;
    }

    /// Asks the signer which relays to use. The app does this once after connecting. The answer also
    /// shows that the signer is there.
    fn follow_signer(&mut self) -> Task<cosmic::Action<Message>> {
        self.ask_signer(async |attempt, signer| {
            Message::Followed(attempt, signer.follow_relays().await)
        })
    }

    /// Asks the signer whether it is still there, without notifying the user's phone. The app does
    /// this only while the Account panel is open.
    fn check_quietly(&mut self) -> Task<cosmic::Action<Message>> {
        if let Account::SignedIn { link, .. } = &self.account
            && link.signer().is_some_and(RemoteSigner::can_check_quietly)
        {
            self.check_signer(Reach::Quietly)
        } else {
            Task::none()
        }
    }

    fn check_signer(&mut self, reach: Reach) -> Task<cosmic::Action<Message>> {
        self.ask_signer(async move |attempt, signer| {
            Message::Checked(attempt, signer.check(reach).await)
        })
    }

    /// Asks the signer something, unless it is being asked already.
    fn ask_signer<F>(
        &mut self,
        ask: impl FnOnce(Attempt, RemoteSigner) -> F,
    ) -> Task<cosmic::Action<Message>>
    where
        F: Future<Output = Message> + Send + 'static,
    {
        let Account::SignedIn { link, .. } = &self.account else {
            return Task::none();
        };
        let Some(signer) = link.signer().filter(|_| self.checks.running.is_none()) else {
            return Task::none();
        };
        let (task, handle) = cosmic::task::future(ask(self.attempt, signer.clone())).abortable();
        self.checks.running = Some(handle);
        task
    }

    fn followed(&mut self, attempt: Attempt, followed: Followed) -> Task<cosmic::Action<Message>> {
        let moved = match followed {
            Followed::Stayed(check) => {
                self.checked(attempt, check);
                return Task::none();
            }
            Followed::Moved(moved) => *moved,
        };
        let SignedIn { signer, session } = moved;
        let link = match &mut self.account {
            Account::SignedIn { link, .. } if attempt == self.attempt => link,
            // The user signed out meanwhile.
            _ => return Task::future(signer.shutdown()).discard(),
        };
        let old = link.signer().cloned();
        *link = Link::Connected(signer);
        self.checks.finished(Check::Answered);
        let saving = self.saving.clone();
        Task::future(async move {
            // Until Nodyn closes, this matters to nobody. The next start asks again.
            if let Err(error) = saving.save(&KeyringStore, &session).await {
                eprintln!("nodyn: could not save the signer's relays: {error}");
            }
            if let Some(old) = old {
                old.shutdown().await;
            }
        })
        .discard()
    }

    fn checked(&mut self, attempt: Attempt, check: Check) {
        // From a connection that has been replaced or closed.
        if attempt != self.attempt {
            return;
        }
        let reachable = self.checks.finished(check);
        if let Account::SignedIn { link, .. } = &mut self.account
            && let Some(signer) = link.signer().cloned()
        {
            *link = Link::checked(signer, reachable);
        }
    }

    /// Tries to reach the signer again: with a check if there is still a connection to its
    /// relays, or else from the saved session.
    fn retry(&mut self) -> Task<cosmic::Action<Message>> {
        let Account::SignedIn { link, .. } = &mut self.account else {
            return Task::none();
        };
        match link {
            Link::Silent { retrying, .. } => {
                if *retrying {
                    return Task::none();
                }
                *retrying = true;
                // A quiet check may be running, which would not notify the user's phone.
                if let Some(quiet) = self.checks.running.take() {
                    quiet.abort();
                    self.attempt += 1;
                }
                self.check_signer(Reach::Everywhere)
            }
            Link::Offline | Link::Refused => {
                *link = Link::Reconnecting { again: true };
                self.error = None;
                self.reconnect(None, Reach::Everywhere)
            }
            Link::Connected(_) | Link::Reconnecting { .. } => Task::none(),
        }
    }

    fn sign_in_finished(
        &mut self,
        attempt: Attempt,
        result: Result<SignedIn, SignInError>,
    ) -> Task<cosmic::Action<Message>> {
        if attempt != self.attempt || !self.is_waiting() {
            // The user cancelled, but the signer answered first. The sign-in task
            // already saved the session, so undo that too.
            if let Ok(signed_in) = result {
                return Task::future(async move {
                    signed_in.signer.shutdown().await;
                    let _ = KeyringStore.clear().await;
                })
                .discard();
            }
            return Task::none();
        }
        self.pending = None;
        match result {
            Ok(signed_in) => {
                let SignedIn { signer, session } = signed_in;
                self.error = None;
                self.bunker_input = Typed::default();
                self.signed_in(signer.user(), Link::Connected(signer), &session);
                return self.follow_signer();
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.account = Account::SignedOut;
            }
        }
        Task::none()
    }

    /// Reconnects from `session`, or from the keyring if `None`.
    fn reconnect(
        &mut self,
        session: Option<Session>,
        reach: Reach,
    ) -> Task<cosmic::Action<Message>> {
        self.start(move |attempt| async move {
            let session = match session {
                Some(session) => Ok(session),
                None => KeyringStore
                    .load()
                    .await
                    .and_then(|saved| saved.ok_or(SignInError::NoSession)),
            };
            let result = match session {
                Ok(session) => signer::restore(&session, reach, open_auth_url()).await,
                Err(error) => Err(error),
            };
            Message::Reconnected(attempt, result)
        })
    }

    fn reconnected(
        &mut self,
        attempt: Attempt,
        result: Result<RemoteSigner, SignInError>,
    ) -> Task<cosmic::Action<Message>> {
        let current = attempt == self.attempt
            && matches!(
                self.account,
                Account::SignedIn {
                    link: Link::Reconnecting { .. },
                    ..
                }
            );
        if !current {
            // The user signed out meanwhile: close the connection and keep them
            // signed out.
            if let Ok(signer) = result {
                return Task::future(signer.shutdown()).discard();
            }
            return Task::none();
        }
        self.pending = None;
        let Account::SignedIn { link, .. } = &mut self.account else {
            return Task::none();
        };
        match result {
            Ok(signer) => {
                *link = Link::Connected(signer);
                return self.follow_signer();
            }
            Err(error) if error.ends_session() => {
                self.error = Some(error.to_string());
                return self.end_session(None);
            }
            Err(error) => {
                *link = Link::after_failure(&error);
                // Otherwise the window says it already, for as long as it is so.
                if matches!(error, SignInError::Keyring(_)) {
                    self.error = Some(error.to_string());
                }
            }
        }
        Task::none()
    }

    fn connect_bunker(&mut self) -> Task<cosmic::Action<Message>> {
        let uri = match signer::parse_bunker_uri(&self.bunker_input.0) {
            Ok(uri) => uri,
            Err(error) => {
                // Do not keep a pasted private key in the field.
                if error == SignInError::PrivateKeyRejected {
                    self.bunker_input = Typed::default();
                }
                self.error = Some(error.to_string());
                return Task::none();
            }
        };
        self.error = None;
        self.left_behind = None;
        self.account = Account::WaitingForBunker;
        self.start(move |attempt| async move {
            let result = sign_in(signer::connect_bunker(uri, open_auth_url()).await).await;
            Message::SignInFinished(attempt, result)
        })
    }

    /// Keeps the relays the user chose, once there is at least one and nothing typed is
    /// left out.
    fn save_relays(&mut self) {
        let Some(editor) = &mut self.relay_editor else {
            return;
        };
        if !editor.input.0.trim().is_empty() && !editor.add_typed() {
            return;
        }
        if editor.relays.is_empty() {
            return;
        }
        let relays = editor.relays.clone();
        self.relay_editor = None;
        // Still used until Nodyn closes if they cannot be saved.
        self.error = relays
            .save()
            .err()
            .map(|error| format!("Your sign-in relays could not be saved: {error}"));
        self.sign_in_relays = Some(relays);
    }

    fn show_qr_code(&mut self) -> Task<cosmic::Action<Message>> {
        let Some(relays) = self.sign_in_relays.clone() else {
            self.relay_editor = Some(RelayEditor::first_time());
            return Task::none();
        };
        let request = NostrConnectRequest::new(&relays);
        let uri = request.uri();
        let qr = qr_code::Data::new(&uri).ok().map(Box::new);
        self.error = None;
        self.left_behind = None;
        self.account = Account::WaitingForScan { uri, qr, relays };
        self.start(move |attempt| async move {
            let result = sign_in(request.connect(open_auth_url()).await).await;
            Message::SignInFinished(attempt, result)
        })
    }

    /// Starts a new attempt, replacing any in progress, and keeps its abort handle.
    fn start<F>(&mut self, attempt: impl FnOnce(Attempt) -> F) -> Task<cosmic::Action<Message>>
    where
        F: Future<Output = Message> + Send + 'static,
    {
        self.stop_pending();
        let (task, handle) = cosmic::task::future(attempt(self.attempt)).abortable();
        self.pending = Some(handle);
        task
    }
}

/// Saves a new session before reporting sign-in, so a restart restores it.
async fn sign_in(result: Result<SignedIn, SignInError>) -> Result<SignedIn, SignInError> {
    let signed_in = result?;
    if let Err(error) = KeyringStore.save(&signed_in.session).await {
        signed_in.signer.shutdown().await;
        return Err(error);
    }
    Ok(signed_in)
}

/// Deletes the saved events, then the session. In that order, stopping in between never
/// leaves saved events with nobody signed in. Tries both, and says what is left and what that
/// means. `applet` is whether the applet has been told.
async fn delete_session(
    accounts: &Accounts,
    store: &impl SessionStore,
    applet: Result<(), String>,
) -> Result<(), String> {
    let mut left = Vec::new();
    if let Err(error) = accounts.remove_all_except(None).await {
        left.push(format!(
            "What Nodyn saved from your relays is still on this computer. {error}"
        ));
    }
    if let Err(error) = store.clear().await {
        left.push(format!(
            "Your sign-in is still saved, so Nodyn may sign you in again the next time it \
             starts. {error}"
        ));
    }
    if let Err(error) = applet {
        left.push(format!(
            "The panel applet may still show you as signed in. {error}"
        ));
    }
    if left.is_empty() {
        Ok(())
    } else {
        left.insert(
            0,
            "You are signed out, but Nodyn could not remove everything.".into(),
        );
        Err(left.join("\n\n"))
    }
}

/// Reads the saved session, and deletes events saved for anyone else, in case an earlier
/// sign-out was cut short. Reconnecting happens afterwards, in the background.
async fn load_session(accounts: &Accounts) -> Loaded {
    let loaded = find_session().await;
    let keep = match &loaded {
        Loaded::Session { session, .. } => Some(session.public_key()),
        Loaded::NoSession | Loaded::Discarded(_) => None,
        // Someone may still be signed in.
        Loaded::KeyringFailed(_) => return loaded,
    };
    if let Err(error) = accounts.remove_all_except(keep).await {
        eprintln!("nodyn: could not delete old saved events: {error}");
    }
    loaded
}

async fn find_session() -> Loaded {
    match KeyringStore.load().await {
        Ok(Some(session)) => {
            if let Some(user) = session.user() {
                Loaded::Session { user, session }
            } else {
                let _ = KeyringStore.clear().await;
                Loaded::Discarded(SignInError::CorruptSession(
                    "the saved public key is invalid".into(),
                ))
            }
        }
        Ok(None) => Loaded::NoSession,
        Err(error @ SignInError::CorruptSession(_)) => {
            let _ = KeyringStore.clear().await;
            Loaded::Discarded(error)
        }
        Err(error) => Loaded::KeyringFailed(error),
    }
}

/// Opens an `auth_url` from the signer in the default browser. The core only passes
/// `https` URLs through.
fn open_auth_url() -> AuthUrlCallback {
    Arc::new(|url: String| open_in_browser(&url, "the signer's approval page"))
}

/// Opens a link from a note in the default browser. Checked again here, because `xdg-open`
/// also opens files and other apps.
fn open_link(address: &str) {
    if let Some(link) = WebLink::parse(address) {
        open_in_browser(link.address(), "a link");
    }
}

fn open_in_browser(url: &str, what: &str) {
    match std::process::Command::new("xdg-open").arg(url).spawn() {
        // Reap xdg-open when it exits so it does not linger as a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => eprintln!("nodyn: could not open {what}: {error}"),
    }
}

/// Tells the applet who is signed in. Holds the public `npub` only.
fn publish_account(npub: Option<String>) -> Result<(), String> {
    state_config()
        .and_then(|config| AccountState { npub }.write_entry(&config))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use cosmic::Application;
    use nodyn_core::reader::{RelayAddress, RelayRole};
    use nodyn_core::session::MemoryStore;

    use super::*;
    use crate::people;

    fn relay(address: &str, connection: Connection) -> RelayState {
        RelayState {
            address: RelayAddress::parse(address).unwrap(),
            role: RelayRole::Both,
            connection,
            results: 0,
            failure: None,
        }
    }

    #[test]
    fn keeps_the_latest_state_of_each_relay() {
        let mut reading = Reading::default();
        let (a, b) = ("wss://a.example", "wss://b.example");
        reading.update(
            0,
            Update::Relays(vec![
                relay(a, Connection::Connecting),
                relay(b, Connection::Connecting),
            ]),
        );
        reading.update(0, Update::Relay(relay(b, Connection::Connected)));
        assert_eq!(
            reading.relays,
            [
                relay(a, Connection::Connecting),
                relay(b, Connection::Connected)
            ]
        );
    }

    #[test]
    fn ignores_updates_from_an_earlier_sign_in() {
        let mut reading = Reading::default();
        let relays = vec![relay("wss://a.example", Connection::Connected)];
        reading.update(0, Update::Relays(relays.clone()));
        reading.update(0, Update::Unavailable(Unavailable::NoRelayList));

        reading.reset(None);
        assert!(reading.relays.is_empty() && reading.unavailable.is_none());
        reading.update(0, Update::Relays(relays.clone()));
        reading.update(0, Update::Unavailable(Unavailable::NoRelayList));
        assert!(reading.relays.is_empty() && reading.unavailable.is_none());

        reading.update(1, Update::Relays(relays.clone()));
        assert_eq!(reading.relays, relays);
    }

    const KEY: &str = "82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2";

    fn user() -> PersonKey {
        PersonKey::from_hex(KEY).unwrap()
    }

    fn signed_in() -> App {
        let mut app = App {
            core: cosmic::Core::default(),
            account: Account::Restoring,
            bunker_input: Typed::default(),
            bunker_visible: false,
            sign_in_relays: None,
            relay_editor: None,
            error: None,
            left_behind: None,
            pending: None,
            attempt: 0,
            checks: Checks::default(),
            saving: Saving::default(),
            reading: Reading::default(),
            home: Home::default(),
            opener: None,
            selected_first: None,
            opener_note: None,
            accounts: Accounts::at("unused"),
            is_wide: true,
            shows_pictures: true,
            // Never the real settings.
            picture_setting: OtherPictures::at(std::path::Path::new("/dev/null")),
            unsaved_pictures: None,
        };
        app.show_home(user(), Link::Offline, None);
        app
    }

    #[test]
    fn choosing_a_view_closes_the_panel() {
        let mut app = signed_in();
        let _ = app.update(Message::OpenAccount);
        assert_eq!(app.home.panel, Some(Panel::Account));
        let _ = app.update(Message::Show(View::Followers));
        let followers = Home {
            view: View::Followers,
            ..Home::default()
        };
        assert_eq!(app.home, followers);
    }

    #[test]
    fn close_and_escape_close_the_panel_and_move_focus() {
        let mut app = signed_in();
        let _ = app.update(Message::Show(View::Following));
        for escape in [false, true] {
            let _ = app.update(Message::OpenAccount);
            let focus = if escape {
                app.on_escape()
            } else {
                app.update(Message::ClosePanel)
            };
            assert_eq!(focus.units(), 1);
            assert_eq!((app.home.view, app.home.panel), (View::Following, None));
        }
        // Nothing to close, so focus stays where it is.
        assert_eq!(app.on_escape().units(), 0);
    }

    #[test]
    fn closing_a_profile_returns_focus_to_what_opened_it() {
        let mut app = signed_in();
        let row = widget::Id::new("row");
        let _ = app.update(Message::OpenProfile(user(), row.clone()));
        assert_eq!(app.home.panel, Some(Panel::Profile(user())));
        assert_eq!(app.opener, Some(row.clone()));
        assert_eq!(app.on_escape().units(), 1);
        assert_eq!((app.home.panel, &app.opener), (None, &None));

        // Account can be opened over it, and then gets the focus.
        let _ = app.update(Message::OpenProfile(user(), row));
        let _ = app.update(Message::OpenAccount);
        assert_eq!(app.opener, Some(widgets::account_button()));
    }

    fn note(number: u64, content: &str) -> Event {
        people::tests::event(user(), 1, number, content)
    }

    /// Signed in, with these notes found.
    async fn with_notes(notes: Vec<Event>) -> App {
        let (_updates, reader) = people::tests::reader().await;
        let mut app = signed_in();
        let sign_in = app.reading.sign_in;
        let request = request_newest(&reader)[0].unwrap();
        let saved = Update::Saved {
            request,
            events: notes,
        };
        let _ = app.update(Message::Reading(sign_in, saved));
        app
    }

    #[tokio::test]
    async fn copying_a_note_gives_its_original_text() {
        let text = format!("With  nostr:{}\u{200b} today", user().npub());
        let mut app = with_notes(vec![note(1, &text)]).await;
        assert_eq!(copied(app.update(Message::CopyNote(0))), text);
        assert_eq!(app.reading.notes.copied, Some(0));
    }

    #[tokio::test]
    async fn a_note_deleted_meanwhile_does_not_stop_a_profile_closing() {
        let mut app = with_notes(vec![note(1, "Hello")]).await;
        let sign_in = app.reading.sign_in;
        let id = widget::Id::new("note-0-0-0");
        let _ = app.update(Message::OpenMention(user(), id, 0));
        assert_eq!(app.home.panel, Some(Panel::Profile(user())));
        let deleted = Update::Deleted(vec!["1-1".into()]);
        let _ = app.update(Message::Reading(sign_in, deleted));
        // Something still gets the focus.
        assert_eq!(app.update(Message::ClosePanel).units(), 1);
        assert_eq!(app.reading.notes.rows(&app.reading.people), []);
    }

    #[tokio::test]
    async fn signing_out_forgets_the_notes() {
        let mut app = with_notes(vec![note(1, "Hello")]).await;
        assert_ne!(app.reading.notes.rows(&app.reading.people), []);
        app.reading.reset(None);
        assert_eq!(app.reading.notes.rows(&app.reading.people), []);
    }

    #[test]
    fn copy_gives_the_whole_npub_and_says_so_until_the_panel_changes() {
        let mut app = signed_in();
        let _ = app.update(Message::OpenAccount);
        assert!(!app.home.copied);
        let task = app.update(Message::CopyNpub(user()));
        assert!(app.home.copied);
        assert_eq!(copied(task), user().npub());
        let _ = app.update(Message::ClosePanel);
        let _ = app.update(Message::OpenAccount);
        assert!(!app.home.copied);
    }

    /// The text that a task puts on the clipboard.
    fn copied(task: Task<cosmic::Action<Message>>) -> String {
        use cosmic::iced::runtime::{Action, clipboard, task::into_stream};
        let mut actions = into_stream(task).unwrap();
        match cosmic::iced::futures::executor::block_on(actions.next()) {
            Some(Action::Clipboard(clipboard::Action::Write { contents, .. })) => contents,
            _ => panic!("nothing was copied"),
        }
    }

    #[tokio::test]
    async fn signing_in_again_forgets_everyone() {
        let (_updates, reader) = people::tests::reader().await;
        let request = request_newest(&reader)[0].unwrap();
        let mut app = signed_in();
        let sign_in = app.reading.sign_in;
        let found = || {
            let events = vec![people::tests::event(user(), 0, 1, r#"{"name":"Mari"}"#)];
            Message::Reading(sign_in, Update::Saved { request, events })
        };
        let _ = app.update(found());
        assert!(app.reading.people.profile(user()).is_some());
        app.show_home(user(), Link::Offline, None);
        assert!(app.reading.people.profile(user()).is_none());
        // Late, from the sign-in before.
        let _ = app.update(found());
        assert!(app.reading.people.profile(user()).is_none());
    }

    #[test]
    fn the_picture_is_forgotten_with_its_user() {
        let mut app = signed_in();
        let sign_in = app.reading.sign_in;
        let picture = || Picture::from_pixels(256, vec![9; 256 * 256 * 4]);
        assert!(picture().is_some());
        let sent = |picture| Message::Reading(sign_in, Update::Picture(picture));
        let _ = app.update(sent(picture()));
        assert!(app.reading.picture.is_some());
        let _ = app.update(sent(None));
        assert!(app.reading.picture.is_none());

        let _ = app.update(sent(picture()));
        app.show_home(user(), Link::Offline, None);
        assert!(app.reading.picture.is_none());
        // Late, from the sign-in before.
        let _ = app.update(sent(picture()));
        assert!(app.reading.picture.is_none());

        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, Update::Picture(picture())));
        assert!(app.reading.picture.is_some());
        app.sign_out_locally(None);
        assert!(app.reading.picture.is_none());
    }

    #[tokio::test]
    async fn a_slow_profile_does_not_hold_up_refresh() {
        let (_updates, reader) = people::tests::reader().await;
        let mut app = signed_in();
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, Update::Started(reader)));
        let _ = app.update(Message::OpenProfile(user(), widgets::account_button()));
        for request in app.reading.checking.unfinished.clone() {
            let _ = app.update(Message::Reading(sign_in, Update::Finished(request)));
        }
        assert!(app.reading.checking.unfinished.is_empty());
        let _ = app.update(Message::Refresh);
        assert_eq!(app.reading.checking.unfinished.len(), 3);
    }

    #[test]
    fn each_sign_in_starts_at_the_notes() {
        let mut app = signed_in();
        let _ = app.update(Message::Show(View::Following));
        let _ = app.update(Message::OpenAccount);
        app.show_home(user(), Link::Offline, None);
        assert_eq!(app.home, Home::default());
    }

    fn person(number: u32) -> PersonKey {
        PersonKey::from_hex(&format!("{number:064x}")).unwrap()
    }

    /// Tells the app of a follow list with these people, oldest follow first.
    async fn follow(app: &mut App, created_at: u64, people: &[PersonKey]) {
        let (_updates, reader) = people::tests::reader().await;
        let list = crate::follows::tests::list(user(), created_at, people);
        let update = Update::Saved {
            request: request_newest(&reader)[0].unwrap(),
            events: vec![list],
        };
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, update));
    }

    #[tokio::test]
    async fn the_first_person_is_selected_when_the_list_opens_or_arrives() {
        let mut app = signed_in();
        follow(&mut app, 1, &[person(1), person(2)]).await;
        // Only in the list, not beside the notes.
        assert_eq!(app.home.selected, None);
        let _ = app.update(Message::Show(View::Following));
        assert_eq!((app.home.selected, app.home.panel), (Some(person(2)), None));

        let mut app = signed_in();
        let _ = app.update(Message::Show(View::Following));
        assert_eq!(app.home.selected, None);
        follow(&mut app, 1, &[person(1), person(2)]).await;
        assert_eq!(app.home.selected, Some(person(2)));
        // A newer list and a search both leave it.
        follow(&mut app, 2, &[person(1), person(2), person(3)]).await;
        let _ = app.update(Message::SearchPeople(View::Following, "nobody".into()));
        assert_eq!(app.home.selected, Some(person(2)));

        // Opening the list again starts afresh.
        let _ = app.update(Message::Show(View::Notes));
        assert_eq!(app.home.selected, None);
        let _ = app.update(Message::Show(View::Following));
        assert_eq!(app.home.selected, Some(person(3)));
        assert_eq!(app.reading.follows.listing.query(), "");
    }

    #[tokio::test]
    async fn closing_a_panel_goes_back_to_whoever_is_selected() {
        let mut app = signed_in();
        follow(&mut app, 1, &[person(1), person(2)]).await;
        let _ = app.update(Message::Show(View::Following));
        let row = widget::Id::new("row");
        let _ = app.update(Message::OpenProfile(person(1), row));
        assert_eq!(app.home.panel, Some(Panel::Profile(person(1))));
        let _ = app.update(Message::OpenAccount);
        assert_eq!(app.home.panel, Some(Panel::Account));
        assert_eq!(app.update(Message::ClosePanel).units(), 1);
        assert_eq!((app.home.selected, app.home.panel), (Some(person(1)), None));

        // Beside the notes, nobody stays selected.
        let _ = app.update(Message::Show(View::Notes));
        let _ = app.update(Message::OpenProfile(person(1), widget::Id::new("row")));
        assert_eq!(app.home.selected, None);
    }

    #[tokio::test]
    async fn signing_out_forgets_who_is_followed() {
        let mut app = signed_in();
        follow(&mut app, 1, &[person(1)]).await;
        assert_eq!(app.reading.follows.nobody(), None);
        app.reading.reset(None);
        assert_eq!(app.reading.follows.listing.everyone(), []);
        follow(&mut app, 2, &[person(1)]).await;
        assert_eq!(app.reading.follows.listing.everyone(), []);
    }

    #[tokio::test]
    async fn the_feed_is_asked_for_once_it_is_opened() {
        let (_updates, reader) = people::tests::reader().await;
        let mut app = signed_in();
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, Update::Started(reader)));
        follow(&mut app, 1, &[person(1), user()]).await;
        let theirs = people::tests::event(person(1), 1, 5, "Hello");
        let saved = || Update::Saved {
            request: *app.reading.checking.unfinished.iter().next().unwrap(),
            events: vec![theirs.clone(), people::tests::event(user(), 1, 6, "Mine")],
        };
        let saved = saved();
        let _ = app.update(Message::Reading(sign_in, saved));
        // Nodyn opens on the user's own notes.
        assert_eq!(app.home.view, View::Notes);
        let _ = app.update(Message::Refresh);
        assert!(!app.reading.feed.checking.is_running());
        assert_eq!(app.reading.feed.rows().len(), 2, "a day and a note");

        let _ = app.update(Message::Show(View::Feed));
        let asked = app.reading.feed.checking.unfinished.clone();
        assert_eq!(asked.len(), 1);
        let _ = app.update(Message::Show(View::Notes));
        let _ = app.update(Message::Show(View::Feed));
        assert_eq!(app.reading.feed.checking.unfinished, asked);
        // The feed can be refreshed while the user's own notes are still being checked.
        for request in asked.clone() {
            let _ = app.update(Message::Reading(sign_in, Update::Finished(request)));
        }
        let own = app.reading.checking.unfinished.clone();
        let _ = app.update(Message::Refresh);
        assert!(app.reading.feed.checking.is_running());
        assert_eq!(app.reading.checking.unfinished, own);

        app.reading.reset(None);
        assert!(app.reading.feed.is_empty() && !app.reading.feed.is_open());
    }

    #[tokio::test]
    async fn a_profile_opened_from_the_feed_closes_back_to_it() {
        let mut app = signed_in();
        follow(&mut app, 1, &[person(1)]).await;
        let theirs = people::tests::event(person(1), 1, 5, "Hello");
        app.reading.feed.add(&[theirs]);
        let _ = app.update(Message::Show(View::Feed));
        let number = app.reading.feed.note(0).note.number;
        let id = widget::Id::new("author");
        let _ = app.update(Message::OpenMention(person(1), id, number));
        // Beside the feed or over it, but nobody is selected as in a list of people.
        assert_eq!(app.home.panel, Some(Panel::Profile(person(1))));
        assert_eq!(app.home.selected, None);
        assert_eq!(app.update(Message::ClosePanel).units(), 1);
        assert_eq!((app.home.view, app.home.panel), (View::Feed, None));
        assert_eq!(copied(app.update(Message::CopyNote(number))), "Hello");
        // Tabs are apart from those of the user's own notes.
        let _ = app.update(Message::ShowTab(crate::notes::Tab::Replies));
        assert_eq!(app.reading.feed.tab, crate::notes::Tab::Replies);
        assert_eq!(app.reading.notes.tab, crate::notes::Tab::Notes);
    }

    async fn followed(app: &mut App, people: &[PersonKey]) {
        let (_updates, reader) = people::tests::reader().await;
        let follower = |person: &PersonKey| reader::Follower {
            person: *person,
            follows: true,
        };
        let update = Update::Followers {
            request: reader.find_followers().unwrap(),
            people: people.iter().map(follower).collect(),
        };
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, update));
    }

    #[tokio::test]
    async fn followers_have_a_list_of_their_own() {
        let mut app = signed_in();
        follow(&mut app, 1, &[person(1), person(2)]).await;
        followed(&mut app, &[person(3), person(2)]).await;
        // Someone the user follows comes first.
        let everyone = |app: &App| app.reading.followers.listing.everyone().to_vec();
        assert_eq!(everyone(&app), [person(2), person(3)]);
        assert!(app.reading.follows.listing.is_marked(person(2)));
        assert!(app.reading.followers.listing.is_marked(person(2)));

        let _ = app.update(Message::Show(View::Followers));
        assert_eq!(app.home.selected, Some(person(2)));
        let _ = app.update(Message::SearchPeople(View::Followers, "x".into()));
        let _ = app.update(Message::FilterPeople(View::Followers, Filter::Unmarked));
        assert_eq!(app.reading.follows.listing.query(), "");
        assert_eq!(app.reading.follows.listing.filter(), Filter::Everyone);
        let _ = app.update(Message::Show(View::Followers));
        assert_eq!(app.reading.followers.listing.query(), "");
        assert_eq!(app.reading.followers.listing.filter(), Filter::Everyone);

        // The first person stays selected until the user chooses someone.
        let mut late = signed_in();
        let _ = late.update(Message::Show(View::Followers));
        followed(&mut late, &[person(3), person(2)]).await;
        assert_eq!(late.home.selected, Some(person(2)));
        followed(&mut late, &[person(1)]).await;
        assert_eq!(late.home.selected, Some(person(2)));
        late.reading.arrange_followers();
        late.select_first();
        assert_eq!(late.home.selected, Some(person(1)));
        let _ = late.update(Message::OpenProfile(person(3), widget::Id::new("row")));
        let _ = late.update(Message::ClosePanel);
        late.select_first();
        assert_eq!(late.home.selected, Some(person(3)));

        // Nobody moves from under the pointer.
        let _ = app.update(Message::PointAtFollowers(true));
        followed(&mut app, &[person(1)]).await;
        follow(&mut app, 2, &[person(1)]).await;
        assert_eq!(everyone(&app), [2, 3, 1].map(person));
        let _ = app.update(Message::Show(View::Notes));
        assert_eq!(everyone(&app), [1, 2, 3].map(person));

        app.reading.reset(None);
        assert!(everyone(&app).is_empty() && app.reading.followers.all().is_empty());
    }

    /// With no relay to ask, every request finishes at once without an answer.
    #[tokio::test]
    async fn people_nobody_can_say_anything_about_are_not_asked_about_forever() {
        let (mut updates, reader) = people::tests::reader().await;
        let mut app = with_notes(vec![note(1, &format!("nostr:{}", person(1).npub()))]).await;
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, Update::Started(reader)));
        let mut finished = 0;
        let quiet = Duration::from_millis(500);
        while let Ok(Some(update)) = tokio::time::timeout(quiet, updates.next()).await {
            finished += usize::from(matches!(update, Update::Finished(_)));
            assert!(finished < 50, "it never stops asking");
            let _ = app.update(Message::Reading(sign_in, update));
        }
        assert!(app.reading.unavailable.is_some());
    }

    fn relay_list(app: &App) -> Vec<&str> {
        let editor = app.relay_editor.as_ref().unwrap();
        editor.relays.iter().collect()
    }

    #[test]
    fn a_qr_code_needs_the_user_to_choose_relays_first() {
        let mut app = signed_in();
        app.account = Account::SignedOut;
        let _ = app.update(Message::ShowQrCode);
        assert!(matches!(app.account, Account::SignedOut));
        assert_ne!(relay_list(&app), [] as [&str; 0]);
        // There is no earlier choice to go back to.
        let _ = app.update(Message::CancelRelays);
        assert!(app.relay_editor.is_some());
    }

    #[test]
    fn changing_relays_can_be_cancelled() {
        let mut app = signed_in();
        app.account = Account::SignedOut;
        let chosen = SignInRelays::suggested();
        app.sign_in_relays = Some(chosen.clone());
        let _ = app.update(Message::EditRelays);
        let _ = app.update(Message::RemoveRelay(0));
        let _ = app.update(Message::RelayInput(Typed("relay.example".into())));
        let _ = app.update(Message::AddRelay);
        assert_eq!(relay_list(&app).last(), Some(&"wss://relay.example"));
        let _ = app.update(Message::CancelRelays);
        assert!(app.relay_editor.is_none());
        assert_eq!(app.sign_in_relays, Some(chosen));
    }

    /// Neither of these saves, so the test leaves the real settings alone.
    #[test]
    fn relays_are_not_saved_with_a_mistake_or_none_at_all() {
        let mut app = signed_in();
        app.account = Account::SignedOut;
        let _ = app.update(Message::EditRelays);
        let _ = app.update(Message::RelayInput(Typed("ws://relay.example".into())));
        let _ = app.update(Message::SaveRelays);
        let editor = app.relay_editor.as_ref().unwrap();
        assert!(editor.error.is_some());
        assert_eq!(editor.input.0, "ws://relay.example");

        let _ = app.update(Message::RelayInput(Typed::default()));
        for _ in 0..relay_list(&app).len() {
            let _ = app.update(Message::RemoveRelay(0));
        }
        let _ = app.update(Message::SaveRelays);
        assert!(app.relay_editor.is_some() && app.sign_in_relays.is_none());
    }

    #[test]
    fn a_private_key_does_not_stay_in_the_relay_field() {
        let mut app = signed_in();
        app.account = Account::SignedOut;
        let _ = app.update(Message::EditRelays);
        let key = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        let _ = app.update(Message::RelayInput(Typed(key.into())));
        let _ = app.update(Message::AddRelay);
        let editor = app.relay_editor.as_ref().unwrap();
        assert!(editor.input.0.is_empty() && editor.error.is_some());
    }

    #[tokio::test]
    async fn refresh_waits_for_the_last_requests() {
        let settings = ReaderSettings::new(KEY, []).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let mut updates = Box::pin(reader::read(settings, Accounts::at(folder.path())));
        let mut reading = Reading::default();
        // Nothing to ask yet.
        reading.refresh();
        assert!(reading.checking.unfinished.is_empty());

        reading.update(0, updates.next().await.unwrap());
        let first = reading.checking.unfinished.clone();
        assert_eq!(first.len(), 3);
        reading.refresh();
        assert_eq!(reading.checking.unfinished, first);

        while !reading.checking.unfinished.is_empty() {
            reading.update(0, updates.next().await.unwrap());
        }
        reading.refresh();
        assert_eq!(reading.checking.unfinished.len(), 3);
        assert!(reading.checking.unfinished.is_disjoint(&first));
    }

    /// The app, reading for real with no relays to ask, once the first check is over.
    async fn reading_nothing() -> (
        std::pin::Pin<Box<dyn Stream<Item = Update> + Send>>,
        tempfile::TempDir,
        App,
    ) {
        let settings = ReaderSettings::new(KEY, []).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let mut updates: std::pin::Pin<Box<dyn Stream<Item = Update> + Send>> =
            Box::pin(reader::read(settings, Accounts::at(folder.path())));
        let mut app = signed_in();
        while app.reading.checking.outcome().is_none() || app.reading.checking.is_running() {
            let update = updates.next().await.unwrap();
            let _ = app.update(Message::Reading(app.reading.sign_in, update));
        }
        (updates, folder, app)
    }

    #[tokio::test]
    async fn trying_again_looks_for_the_relay_list_again() {
        use crate::checking::Problem;

        let (mut updates, _folder, mut app) = reading_nothing().await;
        let unreachable = Unavailable::SignInRelaysUnreachable;
        let problem = Some(Problem::Unavailable(unreachable));
        assert_eq!(app.reading.checking.problem(), problem);
        assert_eq!(app.reading.unavailable, Some(unreachable));

        // Both, while neither can be reached.
        assert_eq!(app.update(Message::RetryAll).units(), 1);
        assert!(matches!(link(&app), Link::Reconnecting { again: true }));
        assert_eq!(app.reading.unavailable, None);
        assert!(app.reading.checking.is_running());
        let running = app.reading.checking.unfinished.clone();
        let _ = app.update(Message::Refresh);
        assert_eq!(app.reading.checking.unfinished, running);
        while app.reading.checking.is_running() {
            let update = updates.next().await.unwrap();
            let _ = app.update(Message::Reading(app.reading.sign_in, update));
        }
        assert_eq!(app.reading.unavailable, Some(unreachable));
    }

    /// The reader goes with the test, and what it would say is made up here.
    #[tokio::test]
    async fn a_relay_that_comes_back_is_checked_without_being_asked() {
        let (_updates, _folder, mut app) = reading_nothing().await;
        let a = |connection| relay("wss://a.example", connection);
        let reading = &mut app.reading;
        reading.update(1, Update::Relays(vec![a(Connection::Disconnected)]));
        reading.refresh();
        let failed = || Err(nodyn_core::reader::RelayFailure::Unreachable);
        let fail = |reading: &mut Reading| {
            // Every request, one of which is for the notes.
            for request in reading.checking.unfinished.clone() {
                reading
                    .checking
                    .answered(request, a(Connection::Connected).address, &failed());
                reading.update(1, Update::Finished(request));
            }
            assert!(!reading.checking.is_running());
        };
        fail(reading);
        reading.update(1, Update::Relay(a(Connection::Connecting)));
        assert!(!reading.checking.is_running());
        reading.update(1, Update::Relay(a(Connection::Connected)));
        assert!(reading.checking.is_running());

        // It drops and comes back again. That waits for a minute to pass.
        fail(reading);
        reading.update(1, Update::Relay(a(Connection::Disconnected)));
        reading.update(1, Update::Relay(a(Connection::Connected)));
        assert!(!reading.checking.is_running());
    }

    #[test]
    fn a_signer_that_cannot_be_reached_is_reported_once() {
        for (error, is_shown) in [
            (SignInError::Timeout, false),
            (SignInError::Rejected("Visit evil.example".into()), false),
            (SignInError::Signer("relay down".into()), false),
            (SignInError::Keyring("locked".into()), true),
        ] {
            let mut app = signed_in();
            app.show_home(user(), Link::Reconnecting { again: false }, None);
            let _ = app.update(Message::Reconnected(app.attempt, Err(error)));
            assert!(matches!(link(&app), Link::Offline | Link::Refused));
            assert_eq!(app.error.is_some(), is_shown, "{:?}", app.error);
        }
    }

    /// Reads for real, from a relay address nothing listens on.
    #[tokio::test]
    async fn asks_for_the_users_events_when_reading_starts() {
        let settings = ReaderSettings::new(KEY, []).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let accounts = Accounts::at(folder.path().join("accounts"));
        let mut reading = Reading::default();
        let mut updates = Box::pin(reader::read(settings, accounts.clone()));
        let mut saved = 0;
        while reading.unavailable.is_none() || saved < 4 {
            let update = updates.next().await.unwrap();
            saved += usize::from(matches!(update, Update::Saved { .. }));
            reading.update(0, update);
        }
        // Every saved note, then the newest of each kind.
        assert_eq!(saved, 4);

        let store = MemoryStore::default();
        drop(updates);
        assert_eq!(delete_session(&accounts, &store, Ok(())).await, Ok(()));
        assert_eq!(
            std::fs::read_dir(folder.path().join("accounts"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn a_refusal_is_not_shown_as_offline() {
        assert!(matches!(
            Link::after_failure(&SignInError::Rejected("revoked".into())),
            Link::Refused
        ));
        for error in [
            SignInError::Timeout,
            SignInError::Signer("relay down".into()),
            SignInError::Keyring("locked".into()),
        ] {
            assert!(
                matches!(Link::after_failure(&error), Link::Offline),
                "{error:?}"
            );
        }
    }

    /// A relay that dropped is retried every few seconds.
    #[test]
    fn a_dropped_relay_stays_dropped_until_it_connects() {
        let mut reading = Reading::default();
        let a = |connection| relay("wss://a.example", connection);
        reading.update(0, Update::Unavailable(Unavailable::NoRelayList));
        reading.update(0, Update::Relays(vec![a(Connection::Connecting)]));
        assert_eq!(reading.unavailable, None);
        for (reported, shown) in [
            (Connection::Connecting, Connection::Connecting),
            (Connection::Disconnected, Connection::Disconnected),
            (Connection::Connecting, Connection::Disconnected),
            (Connection::Connected, Connection::Connected),
            (Connection::Connecting, Connection::Connecting),
        ] {
            reading.update(0, Update::Relay(a(reported)));
            assert_eq!(reading.relays[0].connection, shown);
        }
    }

    const CONNECTED: Check = Check::Silent {
        relay_connected: true,
    };
    const DROPPED: Check = Check::Silent {
        relay_connected: false,
    };

    #[test]
    fn silence_counts_only_from_a_signer_that_has_answered_before() {
        let mut checks = Checks::default();
        assert!(checks.finished(CONNECTED));
        assert!(!checks.finished(DROPPED));
        assert!(checks.finished(CONNECTED));
        assert!(checks.finished(Check::Answered));
        assert!(!checks.finished(CONNECTED));
        assert!(!checks.finished(DROPPED));
        assert!(checks.finished(Check::Answered));
    }

    /// Signed in, with a signer that runs until the first of these is dropped.
    async fn with_signer() -> (tokio::task::JoinSet<()>, App) {
        let (running, _, app) = with_sign_in().await;
        (running, app)
    }

    /// The same, with what signing in returned.
    async fn with_sign_in() -> (tokio::task::JoinSet<()>, SignedIn, App) {
        use nostr::prelude::{Keys, PublicKey};
        use nostr_connect::prelude::{
            NostrConnectKeys, NostrConnectRemoteSigner, NostrConnectRequest as SignerRequest,
            NostrConnectSignerActions,
        };

        struct Approve;
        impl NostrConnectSignerActions for Approve {
            fn approve(&self, _: &PublicKey, _: &SignerRequest) -> bool {
                true
            }
        }

        let relay = nostr_sdk::local_relay::LocalRelay::new();
        relay.run().await.unwrap();
        let keys = NostrConnectKeys::new(Keys::generate(), Keys::generate());
        let url = relay.url().await;
        let signer = NostrConnectRemoteSigner::new(keys, [url], None, None).unwrap();
        let uri = signer.bunker_uri();
        let mut running = tokio::task::JoinSet::new();
        running.spawn(async move {
            // Kept running with the signer.
            let _relay = relay;
            let _ = signer.serve(Approve).await;
        });
        // It has no way to say that it is listening.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let signed_in_to = signer::connect_bunker(uri, open_auth_url()).await.unwrap();
        let mut app = signed_in();
        app.show_home(user(), Link::Connected(signed_in_to.signer.clone()), None);
        (running, signed_in_to, app)
    }

    fn link(app: &App) -> &Link {
        match &app.account {
            Account::SignedIn { link, .. } => link,
            _ => panic!("nobody is signed in"),
        }
    }

    fn app_link(app: &mut App) -> &mut Link {
        match &mut app.account {
            Account::SignedIn { link, .. } => link,
            _ => panic!("nobody is signed in"),
        }
    }

    /// The message that a task ends with.
    async fn result(task: Task<cosmic::Action<Message>>) -> Message {
        use cosmic::iced::runtime::{Action, task::into_stream};
        match into_stream(task).unwrap().next().await {
            Some(Action::Output(cosmic::Action::App(message))) => message,
            _ => panic!("the task ended without a message"),
        }
    }

    #[tokio::test]
    async fn the_signer_is_checked_only_while_the_account_panel_is_open() {
        let (_signer, mut app) = with_signer().await;
        assert_eq!(app.update(Message::Minute).units(), 0);
        let check = app.update(Message::OpenAccount);
        assert_eq!(check.units(), 1);
        // One at a time.
        assert_eq!(app.update(Message::Minute).units(), 0);
        let message = result(check).await;
        assert!(matches!(message, Message::Checked(_, Check::Answered)));
        let _ = app.update(message);
        assert!(matches!(link(&app), Link::Connected(_)));
        assert_eq!(app.update(Message::Minute).units(), 1);

        let _ = app.update(Message::Checked(app.attempt, Check::Answered));
        let _ = app.update(Message::ClosePanel);
        assert_eq!(app.update(Message::Minute).units(), 0);
        // There is nothing to check without a connection.
        app.show_home(user(), Link::Offline, None);
        assert_eq!(app.update(Message::OpenAccount).units(), 0);
    }

    #[tokio::test]
    async fn the_signer_status_changes_both_ways() {
        let (_signer, mut app) = with_signer().await;
        let relays = vec![relay("wss://a.example", Connection::Connected)];
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, Update::Relays(relays.clone())));
        for check in [Check::Answered, CONNECTED] {
            let _ = app.update(Message::Checked(app.attempt, check));
        }
        assert!(matches!(
            link(&app),
            Link::Silent {
                retrying: false,
                ..
            }
        ));
        // Reading carries on.
        assert_eq!(
            (app.reading.sign_in, &app.reading.relays),
            (sign_in, &relays)
        );

        let again = app.update(Message::Retry);
        assert!(matches!(link(&app), Link::Silent { retrying: true, .. }));
        let _ = app.update(result(again).await);
        assert!(matches!(link(&app), Link::Connected(_)));
    }

    #[tokio::test]
    async fn trying_again_replaces_a_quiet_check() {
        let (_signer, mut app) = with_signer().await;
        for check in [Check::Answered, CONNECTED] {
            let _ = app.update(Message::Checked(app.attempt, check));
        }
        let quiet = app.update(Message::OpenAccount);
        let attempt = app.attempt;
        assert_eq!(quiet.units(), 1);
        let again = app.update(Message::Retry);
        assert_eq!(again.units(), 1);
        // The quiet one had already finished.
        let _ = app.update(Message::Checked(attempt, CONNECTED));
        assert!(matches!(link(&app), Link::Silent { retrying: true, .. }));
        assert_eq!(app.update(Message::Retry).units(), 0);
        let _ = app.update(result(again).await);
        assert!(matches!(link(&app), Link::Connected(_)));
    }

    #[tokio::test]
    async fn the_signer_is_asked_for_its_relays_after_connecting() {
        let (_signer, mut app) = with_signer().await;
        let signer = link(&app).signer().unwrap().clone();
        *app_link(&mut app) = Link::Reconnecting { again: false };
        let ask = app.update(Message::Reconnected(app.attempt, Ok(signer)));
        // The window does not wait for the answer.
        assert!(matches!(link(&app), Link::Connected(_)));
        assert_eq!(ask.units(), 1);
        // The Account panel's check waits its turn.
        assert_eq!(app.update(Message::OpenAccount).units(), 0);
        let message = result(ask).await;
        // This signer ignores the question, but is there.
        assert!(matches!(
            message,
            Message::Followed(_, Followed::Stayed(Check::Answered))
        ));
        let _ = app.update(message);
        assert!(app.checks.has_answered);
        assert_eq!(app.update(Message::Minute).units(), 1);
    }

    #[tokio::test]
    async fn moving_keeps_reading_and_a_late_move_is_ignored() {
        let (_signer, moved, mut app) = with_sign_in().await;
        let sign_in = app.reading.sign_in;
        let (attempt, move_it) = (app.attempt, Followed::Moved(Box::new(moved)));
        // Saves and closes the old connection. Dropped, so the real keyring is not used.
        let after = app.update(Message::Followed(attempt, move_it.clone()));
        assert_eq!(after.units(), 1);
        assert!(app.checks.has_answered && matches!(link(&app), Link::Connected(_)));
        assert_eq!(app.reading.sign_in, sign_in);

        // Dropped, so nothing real is deleted.
        let _ = app.update(Message::SignOut);
        let _ = app.update(Message::Followed(attempt, move_it));
        assert!(matches!(app.account, Account::SigningOut));
    }

    #[tokio::test]
    async fn a_check_of_an_earlier_connection_is_ignored() {
        let (_signer, mut app) = with_signer().await;
        let old = app.attempt;
        let _ = app.update(Message::Checked(old, Check::Answered));
        app.stop_pending();
        let _ = app.update(Message::Checked(old, DROPPED));
        assert!(matches!(link(&app), Link::Connected(_)));
        assert!(!app.checks.has_answered);
        // Nor once nobody is signed in.
        app.account = Account::SignedOut;
        let _ = app.update(Message::Checked(app.attempt, DROPPED));
        assert!(matches!(app.account, Account::SignedOut));
    }

    /// A keyring that cannot be used.
    struct Locked;

    impl SessionStore for Locked {
        async fn load(&self) -> Result<Option<Session>, SignInError> {
            self.clear().await.map(|()| None)
        }

        async fn save(&self, _: &Session) -> Result<(), SignInError> {
            self.clear().await
        }

        fn clear(&self) -> impl Future<Output = Result<(), SignInError>> {
            std::future::ready(Err(SignInError::Keyring("it is locked".into())))
        }
    }

    #[tokio::test]
    async fn signing_out_says_everything_it_left_behind() {
        const EVENTS: &str = "What Nodyn saved from your relays is still on this computer.";
        const SESSION: &str = "Nodyn may sign you in again the next time it starts.";
        const APPLET: &str = "The panel applet may still show you as signed in.";
        let folder = tempfile::tempdir().unwrap();
        let good = Accounts::at(folder.path().join("none"));
        // Not a folder, so it cannot be read.
        let file = folder.path().join("file");
        std::fs::write(&file, "").unwrap();
        let bad = Accounts::at(file);
        let says = |result: Result<(), String>| {
            let left = result.unwrap_err();
            assert!(left.starts_with("You are signed out, but"), "{left}");
            [EVENTS, SESSION, APPLET].map(|text| left.contains(text))
        };
        let store = MemoryStore::default();
        let failed = || Err("no room".to_owned());
        assert_eq!(
            says(delete_session(&bad, &store, Ok(())).await),
            [true, false, false]
        );
        assert_eq!(
            says(delete_session(&good, &Locked, Ok(())).await),
            [false, true, false]
        );
        assert_eq!(
            says(delete_session(&good, &store, failed()).await),
            [false, false, true]
        );
        assert_eq!(
            says(delete_session(&bad, &Locked, failed()).await),
            [true, true, true]
        );
    }

    #[test]
    fn what_was_left_behind_can_be_deleted_until_a_new_sign_in() {
        let mut app = signed_in();
        // While signed in, there is nothing to try again.
        assert_eq!(app.update(Message::DeleteAgain).units(), 0);
        assert!(matches!(app.account, Account::SignedIn { .. }));

        app.account = Account::SigningOut;
        let _ = app.update(Message::SignedOut(Err("Left.".into())));
        assert!(matches!(app.account, Account::SignedOut));
        assert_eq!(app.left_behind.as_deref(), Some("Left."));
        // The task is dropped, so nothing real is deleted.
        assert_eq!(app.update(Message::DeleteAgain).units(), 1);
        assert!(matches!(app.account, Account::SigningOut));
        let _ = app.update(Message::SignedOut(Ok(())));
        assert_eq!(app.left_behind, None);
        assert_eq!(app.update(Message::DeleteAgain).units(), 0);

        let _ = app.update(Message::SignedOut(Err("Left.".into())));
        app.sign_in_relays = Some(SignInRelays::suggested());
        let _ = app.update(Message::ShowQrCode);
        assert_eq!(app.left_behind, None);
        assert_eq!(app.update(Message::DeleteAgain).units(), 0);
        assert!(matches!(app.account, Account::WaitingForScan { .. }));
    }

    fn numbers(people: &[PersonKey]) -> Vec<u32> {
        let number = |key: &PersonKey| u32::from_str_radix(&key.to_hex()[56..], 16).unwrap();
        people.iter().map(number).collect()
    }

    /// Signed in and reading, with this many followers, in order, some of whom the user follows
    /// too. Stop reading by dropping the first of these.
    async fn with_followers(count: u32) -> (impl Sized, App) {
        let (updates, reader) = people::tests::reader().await;
        let mut app = signed_in();
        let sign_in = app.reading.sign_in;
        let _ = app.update(Message::Reading(sign_in, Update::Started(reader)));
        // The newest follow comes first.
        follow(&mut app, 1, &[3, 2, 1].map(person)).await;
        followed(&mut app, &(1..=count).map(person).collect::<Vec<_>>()).await;
        (updates, app)
    }

    #[tokio::test]
    async fn pictures_are_asked_for_only_of_those_on_screen() {
        let (_updates, mut app) = with_followers(2000).await;
        let shown = |app: &App| numbers(&app.reading.shown);
        // Nothing has been drawn yet.
        assert_eq!(shown(&app), [] as [u32; 0]);
        let _ = app.update(Message::PeopleSeenBeside(View::Following, 0..2));
        assert_eq!(shown(&app), [1, 2, 3]);
        let _ = app.update(Message::PeopleSeenBeside(View::Followers, 20..25));
        let after = u32::try_from(people::PICTURES_AFTER).unwrap();
        let beside: Vec<u32> = [1, 2, 3].into_iter().chain(21..=25 + after).collect();
        assert_eq!(shown(&app), beside);

        // There is no right column in a narrow window, whatever was in it before.
        let _ = app.update(Message::Resized(Size::new(600.0, 700.0)));
        assert_eq!(shown(&app), [] as [u32; 0]);
        let _ = app.update(Message::Resized(Size::new(1264.0, 700.0)));
        assert_eq!(shown(&app), beside);

        // The list, with the profile of the first beside it.
        let _ = app.update(Message::Show(View::Followers));
        let _ = app.update(Message::PeopleSeen(View::Followers, 100..110));
        let list: Vec<u32> = std::iter::once(1).chain(101..=110 + after).collect();
        assert_eq!(shown(&app), list);
        let _ = app.update(Message::Resized(Size::new(600.0, 700.0)));
        assert_eq!(shown(&app), list[1..]);
        // A panel covers it.
        let _ = app.update(Message::OpenProfile(person(105), widget::Id::new("row")));
        assert_eq!(shown(&app), [105]);
        let _ = app.update(Message::OpenAccount);
        assert_eq!(shown(&app), [] as [u32; 0]);
        let _ = app.update(Message::ClosePanel);

        // A search needs everyone's profile, but only the pictures of those it shows.
        let _ = app.update(Message::FilterPeople(View::Followers, Filter::Unmarked));
        let first: Vec<u32> = (4..14 + after).collect();
        assert_eq!(shown(&app), first);
        let _ = app.update(Message::SearchPeople(View::Followers, "nobody".into()));
        assert_eq!(shown(&app), [] as [u32; 0]);

        // Another sign-in starts with nobody.
        app.show_home(user(), Link::Offline, None);
        assert_eq!(app.reading.shown, []);
    }

    #[tokio::test]
    async fn pictures_in_the_feed_are_of_authors_and_never_of_the_user() {
        let (_updates, mut app) = with_followers(3).await;
        let named = format!("With nostr:{}", person(9).npub());
        app.reading.feed.add(&[
            people::tests::event(person(1), 1, 7, &named),
            people::tests::event(person(2), 1, 6, "Hello"),
            people::tests::event(person(1), 1, 5, "Again"),
        ]);
        let _ = app.update(Message::Show(View::Feed));
        let _ = app.update(Message::FeedSeen(0..4));
        // Then the panels, which nobody has scrolled.
        assert_eq!(numbers(&app.reading.shown), [1, 2]);
        let _ = app.update(Message::OpenProfile(user(), widget::Id::new("row")));
        assert_eq!(numbers(&app.reading.shown), [1, 2]);
        let _ = app.update(Message::OpenProfile(person(9), widget::Id::new("row")));
        assert_eq!(numbers(&app.reading.shown), [9, 1, 2]);
        let _ = app.update(Message::Show(View::Notes));
        assert_eq!(app.reading.shown, []);
    }

    #[tokio::test]
    async fn other_peoples_pictures_come_and_go_as_the_reader_says() {
        let (_updates, mut app) = with_followers(3).await;
        let sign_in = app.reading.sign_in;
        let side = Picture::SMALL;
        let picture = Picture::from_pixels(side, vec![9; side as usize * side as usize * 4]);
        assert!(picture.is_some());
        let sent = |people: &[u32], picture| {
            let people = people.iter().copied().map(person).collect();
            Message::Reading(sign_in, Update::OthersPicture { people, picture })
        };
        let _ = app.update(sent(&[1, 2], picture.clone()));
        let of = |app: &App, n| app.reading.people.picture(person(n)).map(image::Handle::id);
        // One copy for both.
        assert!(of(&app, 1).is_some() && of(&app, 1) == of(&app, 2));
        let _ = app.update(sent(&[1], None));
        assert!(of(&app, 1).is_none() && of(&app, 2).is_some());

        app.show_home(user(), Link::Offline, None);
        assert!(of(&app, 2).is_none());
        // Late, from the sign-in before.
        let _ = app.update(sent(&[1], picture));
        assert!(of(&app, 1).is_none());
    }

    #[tokio::test]
    async fn the_choice_about_pictures_is_saved_and_outlives_a_sign_out() {
        let folder = tempfile::tempdir().unwrap();
        let (_updates, mut app) = with_followers(3).await;
        app.picture_setting = OtherPictures::at(folder.path());
        for shown in [false, true, false] {
            let _ = app.update(Message::ShowPictures(shown));
            assert_eq!(app.shows_pictures, shown);
            assert_eq!(app.unsaved_pictures, None);
            assert_eq!(OtherPictures::at(folder.path()).are_shown(), shown);
        }
        app.sign_out_locally(None);
        assert!(!app.shows_pictures);

        // Still followed until Nodyn closes if it cannot be saved.
        app.picture_setting = OtherPictures::at(std::path::Path::new("/dev/null"));
        let _ = app.update(Message::ShowPictures(true));
        assert!(app.shows_pictures && app.unsaved_pictures.is_some());
    }
}
