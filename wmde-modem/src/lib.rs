// SPDX-License-Identifier: GPL-3.0-only

//! A mobile modem, the same for every kind of it.
//!
//! [`watch`] finds the modem and reports it as a stream of [`Event`]s; the [`Modem`] in the
//! first of them takes the requests. Two backends stand behind it: ModemManager for modems with
//! a command port, and the web API of Huawei HiLink sticks, which the system sees as a network
//! card. What a modem does not say is `None`, never a made up value.
//!
//! Message texts, phone numbers and USSD answers are personal. They are left out of the `Debug`
//! output of the types here, and no error carries them, so they cannot end up in the journal.
//! What the modem needs before it works is in [`Status::need`]. Nothing is tried by itself: a PIN
//! code goes to the SIM card once for every call and is not kept.

mod discover;
mod hilink;
mod mm;
mod nm;

use std::fmt;

pub use discover::watch;

/// What the modem says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The network the modem is registered in.
    pub operator: Option<String>,
    pub signal: Option<Bars>,
    pub generation: Option<Generation>,
    pub roaming: bool,
    pub connection: Connection,
    /// What has to be done before the modem works.
    pub need: Option<Need>,
    /// What the user allows for the internet over the modem, nothing if it cannot be switched.
    pub data: Option<Data>,
    pub can: Abilities,
}

/// The choice of the user, whether the modem is online or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Data {
    pub on: bool,
    /// In a foreign network as well.
    pub roaming: bool,
}

/// What this modem can do right now. Not every one has everything: some firmware comes without
/// USSD, and ModemManager offers neither before the SIM card is unlocked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Abilities {
    pub sms: bool,
    pub ussd: bool,
    /// Takes a PIN code with [`Modem::enter_pin`].
    pub pin: bool,
}

/// Signal strength as the bars of an icon, 0 to [`Bars::MAX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bars(u8);

impl Bars {
    pub const MAX: u8 = 4;

    /// From a value on a scale of its own, 0 to `full`. Any signal at all is at least one bar.
    pub fn of(value: u32, full: u32) -> Option<Self> {
        if full == 0 {
            return None;
        }
        let value = value.min(full);
        let bars = (value * u32::from(Self::MAX)).div_ceil(full);
        Some(Self(bars as u8))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Generation {
    G2,
    G3,
    G4,
    G5,
}

/// The data connection to the network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Connection {
    #[default]
    Offline,
    Connecting,
    Connected,
}

/// Why the modem does not work yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// There is no SIM card, or the modem cannot read it.
    Sim,
    /// The SIM card is locked with a PIN code. Counts the attempts left before it wants the PUK
    /// code instead.
    Pin { attempts: Option<u32> },
    /// The PIN code was wrong too often, the SIM card wants the PUK code.
    Puk,
    /// The web page of the modem is closed with a password.
    Password,
}

/// A message, as stored in the modem.
#[derive(Clone, PartialEq, Eq)]
pub struct Sms {
    pub id: SmsId,
    pub from: String,
    pub text: String,
    /// The wall clock of the network when the message was sent.
    pub time: Option<Time>,
}

impl fmt::Debug for Sms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sms")
            .field("id", &self.id)
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

impl Sms {
    /// The same message under another id. Without a time two of them may be alike.
    fn is_same(&self, other: &Self) -> bool {
        self.time.is_some()
            && (self.time, &self.from, &self.text) == (other.time, &other.from, &other.text)
    }
}

/// Names a message to the modem that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SmsId(String);

/// A wall clock time without a zone, the way the network stamps a message. Orders by age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl Time {
    /// `2026-12-22 10:52:01` of HiLink and `2026-12-22T10:52:01+02` of ModemManager.
    fn parse(text: &str) -> Option<Self> {
        let (date, time) = text.trim().split_once(['T', ' '])?;
        let mut date = date.splitn(3, '-');
        let mut time = time.splitn(3, ':');
        let year = date.next()?.parse().ok()?;
        let month = date.next()?.parse().ok()?;
        let day = date.next()?.parse().ok()?;
        let hour = time.next()?.parse().ok()?;
        let minute = time.next()?.parse().ok()?;
        let second = time.next()?.get(..2)?.parse().ok()?;
        let valid = (1..=12).contains(&month)
            && (1..=31).contains(&day)
            && hour < 24
            && minute < 60
            && second < 61;
        valid.then_some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }

    /// The UTC time `seconds` after the start of 1970.
    fn from_unix(seconds: u64) -> Self {
        // Days counted in years that start in March, so that the leap day comes last.
        let days = seconds / 86400 + 719_468;
        let era = days / 146_097;
        let day_of_era = days % 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted = (5 * day_of_year + 2) / 153;
        let month = if shifted < 10 {
            shifted + 3
        } else {
            shifted - 9
        };
        Self {
            year: (year_of_era + era * 400 + u64::from(month <= 2)) as u16,
            month: month as u8,
            day: (day_of_year - (153 * shifted + 2) / 5 + 1) as u8,
            hour: (seconds / 3600 % 24) as u8,
            minute: (seconds / 60 % 60) as u8,
            second: (seconds % 60) as u8,
        }
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// The answer of the network to a USSD request.
#[derive(Clone, PartialEq, Eq)]
pub struct UssdReply {
    pub text: String,
    /// The network waits for a choice, to be sent with [`Modem::ussd`] as well.
    pub more: bool,
}

impl fmt::Debug for UssdReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UssdReply")
            .field("more", &self.more)
            .finish_non_exhaustive()
    }
}

/// What [`watch`] reports. A modem comes with [`Event::Added`], and everything up to
/// [`Event::Removed`] is about it.
#[derive(Debug, Clone)]
pub enum Event {
    Added(Modem),
    Status(Status),
    /// The received messages, the newest first. Sent once at the start and after every change.
    Messages(Vec<Sms>),
    /// A message came in while the modem was watched. Its text is in the list as well.
    NewSms(Sms),
    Removed,
}

/// Takes the requests to the modem. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Modem(Backend);

#[derive(Debug, Clone)]
enum Backend {
    ModemManager(mm::Modem),
    HiLink(hilink::Modem),
}

impl Modem {
    pub async fn send_sms(&self, to: &str, text: &str) -> Result<(), Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.send_sms(to, text).await,
            Backend::HiLink(modem) => modem.send_sms(to, text).await,
        }
    }

    pub async fn delete_sms(&self, id: &SmsId) -> Result<(), Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.delete_sms(id).await,
            Backend::HiLink(modem) => modem.delete_sms(id).await,
        }
    }

    /// Sends a USSD code, or the answer to a network that waits for one.
    pub async fn ussd(&self, text: &str) -> Result<UssdReply, Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.ussd(text).await,
            Backend::HiLink(modem) => modem.ussd(text).await,
        }
    }

    /// Allows or forbids the internet over the modem, for good. Messages and USSD are not
    /// touched.
    pub async fn set_data(&self, on: bool) -> Result<(), Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.set_data(on).await,
            Backend::HiLink(modem) => modem.set_data(on).await,
        }
    }

    /// Allows or forbids the internet in a foreign network, for good.
    pub async fn set_roaming(&self, allowed: bool) -> Result<(), Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.set_roaming(allowed).await,
            Backend::HiLink(modem) => modem.set_roaming(allowed).await,
        }
    }

    /// Unlocks the SIM card. A wrong code costs an attempt, so this is one attempt and no more.
    pub async fn enter_pin(&self, pin: &str) -> Result<(), Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.enter_pin(pin).await,
            // The stick wants the code encrypted in a way of its own.
            Backend::HiLink(_) => Err(Error::Unsupported),
        }
    }

    /// The web page of the modem, if it has one: some things are to be done there only.
    pub fn page(&self) -> Option<String> {
        match &self.0 {
            Backend::ModemManager(_) => None,
            Backend::HiLink(modem) => Some(modem.page()),
        }
    }

    /// Ends a USSD dialogue the network still waits in.
    pub async fn cancel_ussd(&self) -> Result<(), Error> {
        match &self.0 {
            Backend::ModemManager(modem) => modem.cancel_ussd().await,
            Backend::HiLink(modem) => modem.cancel_ussd().await,
        }
    }
}

/// Why a request failed. Holds codes and names only, never what was sent or received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The modem is gone or does not answer.
    Unreachable,
    /// The modem needs this first.
    Needs(Need),
    /// The modem is busy with another request.
    Busy,
    /// The modem cannot do this.
    Unsupported,
    /// The network did not answer in time.
    NoReply,
    /// The user is not allowed to do this.
    Denied,
    /// The PIN code was wrong.
    WrongPin,
    /// The modem or the network refused, with the code or the name of the error.
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("the modem does not answer"),
            Self::Needs(need) => write!(f, "the modem needs something first: {need:?}"),
            Self::Busy => f.write_str("the modem is busy"),
            Self::Unsupported => f.write_str("the modem cannot do this"),
            Self::NoReply => f.write_str("the network did not answer"),
            Self::Denied => f.write_str("not allowed"),
            Self::WrongPin => f.write_str("wrong PIN code"),
            Self::Refused(code) => write!(f, "refused: {code}"),
        }
    }
}

impl std::error::Error for Error {}

async fn proxy<'a>(
    connection: &zbus::Connection,
    service: &'static str,
    path: &'a str,
    interface: &'static str,
) -> zbus::Result<zbus::Proxy<'a>> {
    zbus::proxy::Builder::new(connection)
        .destination(service)
        .path(path)
        .interface(interface)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

/// Tells new messages from those that have been in the modem before.
///
/// It outlives the modem: one that is back after a sleep has its messages read anew, and
/// ModemManager gives all of them other ids, after it was only switched off and on as well.
#[derive(Default)]
struct Inbox {
    /// The modem with its SIM card, for as long as they are the same.
    owner: Option<String>,
    /// Every message of the owner so far, nothing before its first list.
    seen: Option<Vec<Sms>>,
    /// What the modem held the last time, nothing before the first list since it came.
    list: Option<Vec<Sms>>,
}

impl Inbox {
    /// Whether to say whose the messages are before the next list.
    fn is_closed(&self) -> bool {
        self.list.is_none()
    }

    fn open(&mut self, owner: Option<String>) {
        if owner.is_none() || owner != self.owner {
            self.seen = None;
        }
        self.owner = owner;
    }

    /// The modem is gone.
    fn close(&mut self) {
        self.list = None;
    }

    /// The events for the list the modem holds now. The first list of an owner is no news,
    /// whatever is in it: at the start of a session everything would come up again.
    fn update(&mut self, now: Vec<Sms>) -> Vec<Event> {
        if self.list.as_ref() == Some(&now) {
            return Vec::new();
        }
        let listed = self.list.as_deref().unwrap_or_default();
        let seen = self.seen.as_deref().unwrap_or_default();
        // The oldest first, the order they came in.
        let new = now
            .iter()
            .rev()
            // An id is good while the modem is there: the next one may give it out again.
            .filter(|sms| !listed.iter().any(|other| other.id == sms.id))
            .filter(|sms| !seen.iter().any(|other| other.is_same(sms)))
            .cloned();
        let mut events = vec![Event::Messages(now.clone())];
        if self.seen.is_some() {
            events.extend(new.map(Event::NewSms));
        }
        // Among the messages listed before one may have grown by another part.
        let unseen: Vec<_> = now
            .iter()
            .filter(|sms| sms.time.is_some() && !seen.iter().any(|other| other.is_same(sms)))
            .cloned()
            .collect();
        self.seen.get_or_insert_default().extend(unseen);
        self.list = Some(now);
        events
    }
}

/// The newest first; messages without a time go last.
fn sort_messages(messages: &mut [Sms]) {
    messages.sort_by_key(|sms| std::cmp::Reverse(sms.time));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sms(id: &str, time: Option<&str>) -> Sms {
        Sms {
            id: SmsId(id.into()),
            from: "+380501112233".into(),
            text: "your code is 4711".into(),
            time: time.map(|time| Time::parse(time).unwrap()),
        }
    }

    #[test]
    fn bars_share_one_scale() {
        let bars = |value, full| Bars::of(value, full).map(Bars::get);
        assert_eq!(bars(0, 5), Some(0));
        assert_eq!(bars(1, 5), Some(1));
        assert_eq!(bars(3, 5), Some(3));
        assert_eq!(bars(5, 5), Some(4));
        assert_eq!(bars(1, 100), Some(1));
        assert_eq!(bars(51, 100), Some(3));
        assert_eq!(bars(100, 100), Some(4));
        assert_eq!(bars(120, 100), Some(4));
        assert_eq!(bars(3, 0), None);
    }

    #[test]
    fn both_time_formats_are_read() {
        let time = Time::parse("2026-12-22 10:52:01");
        assert_eq!(time, Time::parse("2026-12-22T10:52:01+02"));
        assert_eq!(time, Time::parse("2026-12-22T10:52:01+02:00"));
        assert_eq!(time.map(|t| (t.day, t.hour, t.second)), Some((22, 10, 1)));
        assert!(Time::parse("2026-12-21 23:59:59") < time);
        for wrong in [
            "",
            "2026-12-22",
            "2026-13-22 10:52:01",
            "yesterday 10:52:01",
        ] {
            assert_eq!(Time::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_unix_time_gets_its_date() {
        for (seconds, date) in [
            (0, "1970-01-01 00:00:00"),
            (951_782_400, "2000-02-29 00:00:00"),
            (1_797_929_521, "2026-12-22 08:52:01"),
            (4_107_542_399, "2100-02-28 23:59:59"),
        ] {
            assert_eq!(Time::from_unix(seconds).to_string(), date);
        }
    }

    #[test]
    fn personal_data_stays_out_of_debug_output() {
        let reply = UssdReply {
            text: "balance 120.50".into(),
            more: false,
        };
        let shown = format!(
            "{:?} {:?} {reply:?}",
            sms("7", None),
            Event::NewSms(sms("8", None))
        );
        for secret in ["4711", "380501112233", "120.50"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }

    #[test]
    fn only_messages_not_seen_before_are_new() {
        let mut now = [
            sms("1", Some("2026-12-20 09:00:00")),
            sms("3", Some("2026-12-22 11:00:00")),
            sms("4", None),
            sms("2", Some("2026-12-22 10:00:00")),
        ];
        sort_messages(&mut now);
        let ids: Vec<_> = now.iter().map(|sms| sms.id.0.as_str()).collect();
        assert_eq!(ids, ["3", "2", "1", "4"]);

        let old = vec![now[2].clone(), now[3].clone()];
        let mut inbox = Inbox::default();
        assert_eq!(news(&mut inbox, old), [""; 0]);
        assert_eq!(news(&mut inbox, now.to_vec()), ["2", "3"]);
        assert!(inbox.update(now.to_vec()).is_empty());
    }

    #[test]
    fn a_modem_that_is_back_brings_no_old_news() {
        let first = "2026-12-22 10:00:00";
        let second = "2026-12-22 11:00:00";
        let third = "2026-12-22 12:00:00";
        let owner = || Some("modem and card".to_owned());
        let mut inbox = Inbox::default();
        inbox.open(owner());
        let old = vec![sms("1", Some(second)), sms("0", Some(first))];
        assert_eq!(news(&mut inbox, old), [""; 0]);

        // Switched off and on: other ids, and one message that has come right after.
        let now = vec![
            sms("4", Some(third)),
            sms("3", Some(second)),
            sms("2", Some(first)),
        ];
        assert_eq!(news(&mut inbox, now), ["4"]);

        // Gone and back with the ids from the start, a new message under an old one.
        inbox.close();
        assert!(inbox.is_closed());
        inbox.open(owner());
        let fourth = "2026-12-22 13:00:00";
        let now = vec![sms("1", Some(fourth)), sms("0", Some(third))];
        assert_eq!(news(&mut inbox, now), ["1"]);

        // Another modem, or one that does not say who it is.
        for stranger in [Some("another card".to_owned()), None, None] {
            inbox.close();
            inbox.open(stranger);
            let now = vec![sms("7", Some("2026-12-22 14:00:00"))];
            assert_eq!(news(&mut inbox, now), [""; 0]);
        }
    }

    fn news(inbox: &mut Inbox, now: Vec<Sms>) -> Vec<String> {
        let mut events = inbox.update(now).into_iter();
        assert!(matches!(events.next(), Some(Event::Messages(_))));
        events
            .map(|event| match event {
                Event::NewSms(sms) => sms.id.0,
                event => panic!("{event:?}"),
            })
            .collect()
    }
}
