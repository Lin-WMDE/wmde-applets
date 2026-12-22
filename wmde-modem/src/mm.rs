// SPDX-License-Identifier: GPL-3.0-only

//! ModemManager, `org.freedesktop.ModemManager1` on the system bus.
//!
//! It knows the models, unlocks nothing by itself and exports every modem as an object. The
//! interfaces for messages and USSD are there once the SIM card is usable.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use futures_util::stream::SelectAll;
use futures_util::{FutureExt, StreamExt};
use tokio::sync::mpsc::Sender;
use tokio::time::{sleep, timeout};
use zbus::{DBusError, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Proxy, Variant};

use crate::{
    Abilities, Bars, Connection, Error, Event, Generation, Inbox, Need, Sms, SmsId, Status, Time,
    UssdReply, nm, sort_messages,
};

pub(crate) const BUS: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const MODEM: &str = "org.freedesktop.ModemManager1.Modem";
const MODEM_3GPP: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const SIM: &str = "org.freedesktop.ModemManager1.Sim";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

/// The network may take this long to answer; ModemManager itself waits longer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);

/// How long an unlocked SIM card is waited for: ModemManager looks at the modem anew.
const UNLOCK_WAIT: Duration = Duration::from_millis(500);
const UNLOCK_ATTEMPTS: u32 = 30;

/// Signals come in bunches, and a bunch is worth one look.
const BUNCH: Duration = Duration::from_millis(50);

type Properties = HashMap<String, OwnedVariant>;
type Interfaces = HashMap<String, Properties>;
type Objects = HashMap<OwnedObjectPath, Interfaces>;

#[derive(Clone)]
pub(crate) struct Modem {
    connection: zbus::Connection,
    path: OwnedObjectPath,
}

impl fmt::Debug for Modem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ModemManager({})", self.path.as_str())
    }
}

impl Modem {
    /// The first modem ModemManager has. Does not start the service.
    pub(crate) async fn find(connection: &zbus::Connection) -> Option<Self> {
        if connection.is_bus() {
            let bus = zbus::fdo::DBusProxy::new(connection).await.ok()?;
            if !bus.name_has_owner(BUS.try_into().ok()?).await.ok()? {
                return None;
            }
        }
        let objects = objects(connection).await.ok()?;
        let path = objects
            .into_iter()
            .filter(|(_, interfaces)| interfaces.contains_key(MODEM))
            .map(|(path, _)| path)
            .min_by(|a, b| a.as_str().cmp(b.as_str()))?;
        Some(Self {
            connection: connection.clone(),
            path,
        })
    }

    async fn proxy(&self, interface: &'static str) -> zbus::Result<Proxy<'_>> {
        proxy(&self.connection, self.path.as_str(), interface).await
    }

    /// Nothing when the modem is gone.
    async fn status(&self) -> Result<Option<Status>, Error> {
        let objects = objects(&self.connection).await?;
        let Some(mut status) = objects.get(&self.path).map(status) else {
            return Ok(None);
        };
        status.data = nm::data(&self.connection, self.path.as_str()).await;
        Ok(Some(status))
    }

    pub(crate) async fn set_data(&self, on: bool) -> Result<(), Error> {
        nm::set_data(&self.connection, self.path.as_str(), on).await
    }

    pub(crate) async fn set_roaming(&self, allowed: bool) -> Result<(), Error> {
        let objects = objects(&self.connection).await?;
        let abroad = objects
            .get(&self.path)
            .map(status)
            .is_some_and(|now| now.roaming);
        nm::set_roaming(&self.connection, self.path.as_str(), allowed, abroad).await
    }

    pub(crate) async fn enter_pin(&self, pin: &str) -> Result<(), Error> {
        let modem = self.proxy(MODEM).await?;
        let sim: OwnedObjectPath = modem.get_property("Sim").await?;
        let sim = proxy(&self.connection, sim.as_str(), SIM).await?;
        match within(sim.call::<_, _, ()>("SendPin", &(pin,))).await {
            // The card names what it wants next, and after a wrong code that is a code again.
            Err(Error::Needs(Need::Pin { .. })) => Err(Error::WrongPin),
            Ok(()) => {
                self.resume().await;
                Ok(())
            }
            result => result,
        }
    }

    /// Brings the internet up on a card that has just been unlocked. NetworkManager gave up on
    /// it while it was locked and does not try again by itself.
    async fn resume(&self) {
        for _ in 0..UNLOCK_ATTEMPTS {
            sleep(UNLOCK_WAIT).await;
            match self.status().await {
                Ok(Some(status)) if status.need.is_some() => {}
                Ok(Some(status)) => {
                    let wanted = status.data.is_some_and(|data| data.on);
                    if wanted
                        && status.connection == Connection::Offline
                        && let Err(err) = self.set_data(true).await
                    {
                        tracing::warn!("no internet after the SIM card was unlocked: {err}");
                    }
                    return;
                }
                Ok(None) | Err(_) => return,
            }
        }
    }

    /// The received messages, the newest first.
    async fn messages(&self) -> Result<Vec<Sms>, Error> {
        let paths: Vec<OwnedObjectPath> = self.proxy(MESSAGING).await?.call("List", &()).await?;
        let mut messages = Vec::with_capacity(paths.len());
        for path in paths {
            let properties = proxy(&self.connection, path.as_str(), PROPERTIES).await?;
            // One may be deleted in between.
            if let Ok(sms) = properties.call("GetAll", &(SMS,)).await {
                messages.extend(message(&path, &sms));
            }
        }
        sort_messages(&mut messages);
        Ok(messages)
    }

    pub(crate) async fn send_sms(&self, to: &str, text: &str) -> Result<(), Error> {
        let properties =
            HashMap::from([("number", Variant::from(to)), ("text", Variant::from(text))]);
        let messaging = self.proxy(MESSAGING).await?;
        let path: OwnedObjectPath = messaging.call("Create", &(properties,)).await?;
        let sms = proxy(&self.connection, path.as_str(), SMS).await?;
        let sent = within(sms.call::<_, _, ()>("Send", &())).await;
        // Create leaves the message in the list of the modem whether it was sent or not.
        let _: zbus::Result<()> = messaging.call("Delete", &(&path,)).await;
        sent
    }

    pub(crate) async fn delete_sms(&self, id: &SmsId) -> Result<(), Error> {
        let path = OwnedObjectPath::try_from(id.0.as_str()).map_err(|_| Error::Unsupported)?;
        let messaging = self.proxy(MESSAGING).await?;
        Ok(messaging.call("Delete", &(&path,)).await?)
    }

    pub(crate) async fn ussd(&self, text: &str) -> Result<UssdReply, Error> {
        let ussd = self.proxy(USSD).await?;
        let method = match ussd_state(&ussd).await? {
            UssdState::UserResponse => "Respond",
            UssdState::Active => return Err(Error::Busy),
            UssdState::Idle => "Initiate",
        };
        let text = match within(ussd.call::<_, _, String>(method, &(text,))).await {
            Err(Error::NoReply) => {
                let _ = self.cancel_ussd().await;
                return Err(Error::NoReply);
            }
            text => text?,
        };
        let more = matches!(ussd_state(&ussd).await, Ok(UssdState::UserResponse));
        Ok(UssdReply { text, more })
    }

    pub(crate) async fn cancel_ussd(&self) -> Result<(), Error> {
        Ok(self.proxy(USSD).await?.call("Cancel", &()).await?)
    }
}

/// Reports the modem until it is gone.
///
/// `listening` is a connection for the signals alone. A connection with too many of them waiting
/// to be read stops as a whole, and an answer to a call would never come.
pub(crate) async fn watch(
    modem: &Modem,
    listening: &zbus::Connection,
    events: &Sender<Event>,
) -> Result<(), Error> {
    // Before the first read, so that no change falls in between.
    let mut signals = SelectAll::new();
    signals.push(self::signals(listening).await?);
    if listening.is_bus() {
        for rule in nm::rules()? {
            let stream = MessageStream::for_match_rule(rule, listening, None).await?;
            signals.push(stream);
        }
    }
    let mut last = None;
    let mut inbox = Inbox::default();
    let mut changed = Changed {
        status: true,
        messages: true,
    };

    loop {
        if changed.status {
            let Some(status) = modem.status().await? else {
                return Ok(());
            };
            if last.as_ref() != Some(&status) {
                last = Some(status.clone());
                send(events, Event::Status(status)).await?;
            }
        }
        if changed.messages {
            // Not there until the SIM card is ready.
            if let Ok(messages) = modem.messages().await {
                for event in inbox.update(messages) {
                    send(events, event).await?;
                }
            }
        }
        changed = Changed::default();
        let mut next = signals.next().await;
        sleep(BUNCH).await;
        loop {
            if let Ok(signal) = next.ok_or(Error::Unreachable)? {
                changed.add(&signal, modem);
            }
            match signals.next().now_or_never() {
                Some(another) => next = another,
                None => break,
            }
        }
    }
}

async fn send(events: &Sender<Event>, event: Event) -> Result<(), Error> {
    events.send(event).await.map_err(|_| Error::Unreachable)
}

/// What a signal makes worth reading again.
#[derive(Default)]
struct Changed {
    status: bool,
    messages: bool,
}

impl Changed {
    fn add(&mut self, signal: &zbus::Message, modem: &Modem) {
        let header = signal.header();
        let path = header.path().map(|path| path.as_str()).unwrap_or_default();
        let interface = header.interface().map(|name| name.as_str());
        let of_modem = path == modem.path.as_str();
        // The object manager tells about a modem that is gone and about new interfaces of one
        // that has been unlocked.
        let objects = interface == Some(OBJECT_MANAGER);
        // NetworkManager tells about the data connection.
        self.status |= of_modem || objects || path.starts_with("/org/freedesktop/NetworkManager/");
        // A long message comes in parts: it is complete with a change of its own state.
        self.messages |= path.starts_with(&format!("{ROOT}/SMS/"))
            || objects
            || (of_modem && interface == Some(MESSAGING));
    }
}

/// Every signal of ModemManager.
pub(crate) async fn signals(connection: &zbus::Connection) -> zbus::Result<MessageStream> {
    let rule = MatchRule::builder().msg_type(zbus::message::Type::Signal);
    let rule = if connection.is_bus() {
        rule.sender(BUS)
    } else {
        rule
    };
    MessageStream::for_match_rule(rule.build()?, connection, None).await
}

async fn proxy<'a>(
    connection: &zbus::Connection,
    path: &'a str,
    interface: &'static str,
) -> zbus::Result<Proxy<'a>> {
    crate::proxy(connection, BUS, path, interface).await
}

async fn objects(connection: &zbus::Connection) -> zbus::Result<Objects> {
    proxy(connection, ROOT, OBJECT_MANAGER)
        .await?
        .call("GetManagedObjects", &())
        .await
}

async fn within<T>(call: impl Future<Output = zbus::Result<T>>) -> Result<T, Error> {
    match timeout(REPLY_TIMEOUT, call).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(Error::NoReply),
    }
}

/// `MMModem3gppUssdSessionState`.
enum UssdState {
    Idle,
    Active,
    UserResponse,
}

async fn ussd_state(ussd: &Proxy<'_>) -> Result<UssdState, Error> {
    Ok(match ussd.get_property::<u32>("State").await? {
        2 => UssdState::Active,
        3 => UssdState::UserResponse,
        _ => UssdState::Idle,
    })
}

fn get<T: TryFrom<OwnedVariant>>(properties: &Properties, name: &str) -> Option<T> {
    T::try_from(properties.get(name)?.try_clone().ok()?).ok()
}

fn status(interfaces: &Interfaces) -> Status {
    let empty = Properties::new();
    let modem = interfaces.get(MODEM).unwrap_or(&empty);
    let network = interfaces.get(MODEM_3GPP).unwrap_or(&empty);

    // `MMModemState`: -1 failed, 2 locked, 8 and up registered in a network.
    let state: i32 = get(modem, "State").unwrap_or_default();
    let need = match state {
        // `MMModemStateFailedReason`: the SIM card is missing, or it does not answer.
        -1 => matches!(get(modem, "StateFailedReason"), Some(2u32 | 3)).then_some(Need::Sim),
        // `MMModemLock`. Outside of this state a second PIN may be asked for, which only guards
        // some settings of the card.
        2 => match get(modem, "UnlockRequired") {
            Some(4u32) => Some(Need::Puk),
            _ => Some(Need::Pin {
                attempts: attempts(modem),
            }),
        },
        _ => None,
    };
    let registered = state >= 8;
    let quality: Option<(u32, bool)> = modem.get("SignalQuality").and_then(|value| {
        let value = value.try_clone().ok()?;
        <(u32, bool)>::try_from(Variant::from(value)).ok()
    });
    let operator: Option<String> = get(network, "OperatorName");

    Status {
        operator: operator.filter(|name| registered && !name.is_empty()),
        signal: quality
            .filter(|_| registered)
            .and_then(|(percent, _)| Bars::of(percent, 100)),
        generation: get(modem, "AccessTechnologies").and_then(generation),
        // `MMModem3gppRegistrationState`: roaming, with and without calls.
        roaming: matches!(get(network, "RegistrationState"), Some(5u32 | 7 | 10)),
        connection: match state {
            10 => Connection::Connecting,
            11 => Connection::Connected,
            _ => Connection::Offline,
        },
        need,
        // The interfaces come and go with what the modem can do.
        can: Abilities {
            sms: interfaces.contains_key(MESSAGING),
            ussd: interfaces.contains_key(USSD),
            pin: true,
        },
        // NetworkManager knows.
        data: None,
    }
}

/// The attempts left for the first PIN: `UnlockRetries` counts them for every `MMModemLock`.
fn attempts(modem: &Properties) -> Option<u32> {
    const SIM_PIN: u32 = 2;
    let retries = Variant::from(modem.get("UnlockRetries")?.try_clone().ok()?);
    let retries = HashMap::<u32, u32>::try_from(retries).ok()?;
    retries.get(&SIM_PIN).copied()
}

/// The best of `MMModemAccessTechnology`, a set of flags.
fn generation(technologies: u32) -> Option<Generation> {
    const G5: u32 = 1 << 15;
    const G4: u32 = 1 << 14 | 1 << 16 | 1 << 17;
    const G3: u32 = 0b1_1111 << 5 | 0b111 << 11;
    const G2: u32 = 0b1111 << 1 | 1 << 10;
    [
        (G5, Generation::G5),
        (G4, Generation::G4),
        (G3, Generation::G3),
        (G2, Generation::G2),
    ]
    .into_iter()
    .find(|(flags, _)| technologies != u32::MAX && technologies & flags != 0)
    .map(|(_, generation)| generation)
}

/// Nothing for a message the user has written, a delivery report, and a long message whose
/// parts have not all come yet.
fn message(path: &OwnedObjectPath, properties: &Properties) -> Option<Sms> {
    // `MMSmsPduType`: delivered to the modem, in 3GPP and in CDMA networks.
    let delivered = matches!(get(properties, "PduType"), Some(1u32 | 32));
    // `MMSmsState`: received.
    let complete = get(properties, "State") == Some(3u32);
    (delivered && complete).then(|| Sms {
        id: SmsId(path.as_str().to_owned()),
        from: get(properties, "Number").unwrap_or_default(),
        text: get(properties, "Text").unwrap_or_default(),
        time: get::<String>(properties, "Timestamp").and_then(|time| Time::parse(&time)),
    })
}

impl From<zbus::Error> for Error {
    /// Keeps the name of the error only: its text may quote the request.
    fn from(err: zbus::Error) -> Self {
        let name = match &err {
            zbus::Error::MethodError(name, ..) => name.to_string(),
            // The errors every service shares come under a type of their own.
            zbus::Error::FDO(err) => err.name().to_string(),
            _ => return Self::Unreachable,
        };
        match name.rsplit('.').next().unwrap_or_default() {
            "Unauthorized" | "AccessDenied" => Self::Denied,
            "Unsupported" | "UnknownMethod" | "UnknownInterface" => Self::Unsupported,
            "UnknownObject" | "ServiceUnknown" | "NoReply" | "Disconnected" => Self::Unreachable,
            "InProgress" | "WrongState" | "Retry" | "SimBusy" => Self::Busy,
            "NetworkTimeout" | "Timeout" => Self::NoReply,
            "SimPin" => Self::Needs(Need::Pin { attempts: None }),
            "IncorrectPassword" => Self::WrongPin,
            "SimPuk" => Self::Needs(Need::Puk),
            "SimNotInserted" | "SimFailure" => Self::Needs(Need::Sim),
            name => Self::Refused(name.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests;
