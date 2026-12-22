// SPDX-License-Identifier: GPL-3.0-only

//! Runs the backend against a small ModemManager at the other end of a socket, without a bus.

use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use zbus::{ObjectPath, interface};

use super::*;

const PATH: &str = "/org/freedesktop/ModemManager1/Modem/0";

fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).unwrap()
}

/// A modem registered in a network, as `GetManagedObjects` gives it.
fn interfaces(state: i32) -> Interfaces {
    HashMap::from([
        (
            MODEM.to_owned(),
            HashMap::from([
                ("State".to_owned(), variant(state)),
                ("StateFailedReason".to_owned(), variant(0u32)),
                ("UnlockRequired".to_owned(), variant(3u32)),
                ("AccessTechnologies".to_owned(), variant(1u32 << 14)),
                ("SignalQuality".to_owned(), variant((67u32, true))),
            ]),
        ),
        (
            MODEM_3GPP.to_owned(),
            HashMap::from([
                ("OperatorName".to_owned(), variant("Vodafone UA")),
                ("RegistrationState".to_owned(), variant(1u32)),
            ]),
        ),
        (MESSAGING.to_owned(), Properties::new()),
    ])
}

fn set(interfaces: &mut Interfaces, name: &str, value: OwnedVariant) {
    interfaces
        .get_mut(MODEM)
        .unwrap()
        .insert(name.to_owned(), value);
}

#[test]
fn a_connected_modem_shows_its_network() {
    assert_eq!(
        status(&interfaces(11)),
        Status {
            operator: Some("Vodafone UA".into()),
            signal: Bars::of(67, 100),
            generation: Some(Generation::G4),
            roaming: false,
            connection: Connection::Connected,
            need: None,
            data: None,
            can: Abilities {
                sms: true,
                ussd: false,
                pin: true,
            },
        }
    );
    assert_eq!(status(&interfaces(8)).connection, Connection::Offline);
    // Searching: the last operator and signal are no longer true.
    let searching = status(&interfaces(7));
    assert_eq!((searching.operator, searching.signal), (None, None));
}

#[test]
fn a_locked_or_missing_card_says_what_it_needs() {
    let need = |state, name: &str, value: u32| {
        let mut interfaces = interfaces(state);
        set(&mut interfaces, name, variant(value));
        status(&interfaces).need
    };
    let pin = |attempts| Some(Need::Pin { attempts });
    assert_eq!(need(2, "UnlockRequired", 2), pin(None));
    let mut counted = interfaces(2);
    let retries = HashMap::from([(2u32, 3u32), (4, 10)]);
    set(&mut counted, "UnlockRequired", variant(2u32));
    set(&mut counted, "UnlockRetries", variant(retries));
    assert_eq!(status(&counted).need, pin(Some(3)));
    assert_eq!(need(2, "UnlockRequired", 4), Some(Need::Puk));
    assert_eq!(need(-1, "StateFailedReason", 2), Some(Need::Sim));
    assert_eq!(need(-1, "StateFailedReason", 4), None);
    // The second PIN of a working card is nobody's business.
    assert_eq!(need(11, "UnlockRequired", 3), None);
}

#[test]
fn the_best_technology_names_the_generation() {
    assert_eq!(generation(1 << 1 | 1 << 5), Some(Generation::G3));
    assert_eq!(generation(1 << 9), Some(Generation::G3));
    assert_eq!(generation(1 << 4), Some(Generation::G2));
    assert_eq!(generation(1 << 14 | 1 << 15), Some(Generation::G5));
    assert_eq!(generation(0), None);
    assert_eq!(generation(u32::MAX), None);
}

#[derive(Default)]
struct Shared {
    /// Path, state, PDU type, text.
    messages: Vec<(String, u32, u32, &'static str)>,
    calls: Vec<String>,
    ussd_state: u32,
    off: bool,
}

type State = Arc<Mutex<Shared>>;

struct Manager(Arc<Mutex<Option<Interfaces>>>);

#[interface(name = "org.freedesktop.DBus.ObjectManager")]
impl Manager {
    fn get_managed_objects(&self) -> Objects {
        let modem = self.0.lock().unwrap().clone();
        modem
            .into_iter()
            .map(|interfaces| (OwnedObjectPath::try_from(PATH).unwrap(), interfaces))
            .collect()
    }
}

struct Messaging(State);

#[interface(name = "org.freedesktop.ModemManager1.Modem.Messaging")]
impl Messaging {
    fn list(&self) -> zbus::fdo::Result<Vec<OwnedObjectPath>> {
        let mut state = self.0.lock().unwrap();
        if state.off {
            state.calls.push("List too early".into());
            return Err(zbus::fdo::Error::Failed("not enabled yet".into()));
        }
        let paths = state.messages.iter().map(|(path, ..)| path.as_str());
        Ok(paths
            .map(|p| OwnedObjectPath::try_from(p).unwrap())
            .collect())
    }

    fn delete(&self, path: ObjectPath<'_>) {
        let mut state = self.0.lock().unwrap();
        state.calls.push(format!("Delete {path}"));
        state.messages.retain(|(other, ..)| other != path.as_str());
    }
}

struct Ussd(State);

#[interface(name = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd")]
impl Ussd {
    fn initiate(&self, command: &str) -> String {
        let mut state = self.0.lock().unwrap();
        state.calls.push(format!("Initiate {command}"));
        state.ussd_state = 3;
        "1. Balance".into()
    }

    fn respond(&self, response: &str) -> String {
        let mut state = self.0.lock().unwrap();
        state.calls.push(format!("Respond {response}"));
        state.ussd_state = 1;
        "120.50".into()
    }

    fn cancel(&self) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::AccessDenied("not for *101#".into()))
    }

    #[zbus(property)]
    fn state(&self) -> u32 {
        self.0.lock().unwrap().ussd_state
    }
}

struct StoredSms(State, usize);

#[interface(name = "org.freedesktop.ModemManager1.Sms")]
impl StoredSms {
    #[zbus(property)]
    fn state(&self) -> u32 {
        self.0.lock().unwrap().messages[self.1].1
    }

    #[zbus(property)]
    fn pdu_type(&self) -> u32 {
        self.0.lock().unwrap().messages[self.1].2
    }

    #[zbus(property)]
    fn number(&self) -> String {
        "+380501112233".into()
    }

    #[zbus(property)]
    fn text(&self) -> String {
        self.0.lock().unwrap().messages[self.1].3.into()
    }

    #[zbus(property)]
    fn timestamp(&self) -> String {
        format!("2026-12-22T10:52:0{}+02", self.1)
    }
}

struct Fake {
    modem: Modem,
    server: zbus::Connection,
    state: State,
    object: Arc<Mutex<Option<Interfaces>>>,
}

fn sms_path(number: usize) -> String {
    format!("{ROOT}/SMS/{number}")
}

async fn fake(messages: &[(u32, u32, &'static str)]) -> Fake {
    let state = State::default();
    state.lock().unwrap().messages = messages
        .iter()
        .enumerate()
        .map(|(i, (sms_state, pdu, text))| (sms_path(i), *sms_state, *pdu, *text))
        .collect();
    let object = Arc::new(Mutex::new(Some(interfaces(11))));
    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut server = zbus::connection::Builder::unix_stream(theirs)
        .server(zbus::Guid::generate())
        .p2p()
        .serve_at(ROOT, Manager(object.clone()))
        .serve_at(PATH, Messaging(state.clone()))
        .serve_at(PATH, Ussd(state.clone()));
    for i in 0..messages.len() {
        server = server.serve_at(sms_path(i), StoredSms(state.clone(), i));
    }
    let client = zbus::connection::Builder::unix_stream(ours).p2p();
    let (server, client) = tokio::try_join!(server.build(), client.build()).unwrap();
    let modem = Modem::find(&client).await.unwrap();
    Fake {
        modem,
        server,
        state,
        object,
    }
}

#[tokio::test]
async fn a_ussd_dialogue_goes_on_with_an_answer() {
    let fake = fake(&[]).await;
    let menu = fake.modem.ussd("*101#").await.unwrap();
    assert_eq!((menu.text.as_str(), menu.more), ("1. Balance", true));
    let balance = fake.modem.ussd("1").await.unwrap();
    assert_eq!((balance.text.as_str(), balance.more), ("120.50", false));
    assert_eq!(
        fake.state.lock().unwrap().calls,
        ["Initiate *101#", "Respond 1"]
    );
    // The text of an error may quote the request, so only its kind is kept.
    assert_eq!(fake.modem.cancel_ussd().await, Err(Error::Denied));
}

#[tokio::test]
async fn only_complete_received_messages_are_listed() {
    let fake = fake(&[
        (3, 1, "first"),
        (2, 1, "half of a long"),
        (1, 2, "a draft"),
        (3, 3, "a report"),
        (3, 1, "last"),
    ])
    .await;
    let messages = fake.modem.messages().await.unwrap();
    let texts: Vec<_> = messages.iter().map(|sms| sms.text.as_str()).collect();
    assert_eq!(texts, ["last", "first"]);

    fake.modem.delete_sms(&messages[1].id).await.unwrap();
    assert_eq!(
        fake.state.lock().unwrap().calls,
        [format!("Delete {}", sms_path(0))]
    );
}

#[tokio::test]
async fn the_modem_is_watched_until_it_is_gone() {
    let fake = fake(&[(3, 1, "old"), (2, 1, "long")]).await;
    let (sender, mut events) = mpsc::channel(8);
    let modem = fake.modem.clone();
    let watcher = tokio::spawn(async move {
        let mut inbox = Inbox::default();
        watch(&modem, &modem.connection, &mut inbox, &sender).await
    });
    let changed = |path: String, interface: &'static str| {
        let server = fake.server.clone();
        async move {
            let nothing = (
                interface,
                HashMap::<&str, Variant<'_>>::new(),
                Vec::<&str>::new(),
            );
            server
                .emit_signal(
                    None::<&str>,
                    path,
                    PROPERTIES,
                    "PropertiesChanged",
                    &nothing,
                )
                .await
                .unwrap();
        }
    };

    assert!(matches!(events.recv().await, Some(Event::Status(status)) if status.need.is_none()));
    // What was there before is no news.
    assert!(matches!(events.recv().await, Some(Event::Messages(list)) if list.len() == 1));

    // The last part of the long message comes in.
    fake.state.lock().unwrap().messages[1].1 = 3;
    changed(sms_path(1), SMS).await;
    assert!(matches!(events.recv().await, Some(Event::Messages(list)) if list.len() == 2));
    assert!(matches!(events.recv().await, Some(Event::NewSms(sms)) if sms.text == "long"));

    *fake.object.lock().unwrap() = Some(interfaces(7));
    changed(PATH.to_owned(), MODEM).await;
    assert!(matches!(events.recv().await, Some(Event::Status(status)) if status.signal.is_none()));

    *fake.object.lock().unwrap() = None;
    changed(PATH.to_owned(), MODEM).await;
    assert_eq!(watcher.await.unwrap(), Ok(()));
    assert!(events.recv().await.is_none());
}

#[tokio::test]
async fn messages_are_read_once_the_modem_is_switched_on() {
    let fake = fake(&[(3, 1, "old")]).await;
    fake.state.lock().unwrap().off = true;
    let (sender, mut events) = mpsc::channel(8);
    let modem = fake.modem.clone();
    tokio::spawn(async move {
        let mut inbox = Inbox::default();
        watch(&modem, &modem.connection, &mut inbox, &sender).await
    });
    assert!(matches!(events.recv().await, Some(Event::Status(_))));
    let refused = async {
        while fake.state.lock().unwrap().calls.is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(5), refused).await.unwrap();

    // Nothing but the state of the modem changes: the messages have been loaded before.
    fake.state.lock().unwrap().off = false;
    let nothing = (MODEM, HashMap::<&str, Variant<'_>>::new(), [""; 0]);
    let signal = fake.server.emit_signal(
        None::<&str>,
        PATH,
        PROPERTIES,
        "PropertiesChanged",
        &nothing,
    );
    signal.await.unwrap();
    let event = timeout(Duration::from_secs(5), events.recv()).await;
    assert!(matches!(event, Ok(Some(Event::Messages(list))) if list.len() == 1));
}

#[tokio::test]
async fn unread_signals_do_not_stop_the_calls() {
    let fake = fake(&[]).await;
    let (ours, theirs) = UnixStream::pair().unwrap();
    let speaking = zbus::connection::Builder::unix_stream(theirs)
        .server(zbus::Guid::generate())
        .p2p();
    let listening = zbus::connection::Builder::unix_stream(ours).p2p();
    let (speaking, listening) = tokio::try_join!(speaking.build(), listening.build()).unwrap();

    // With no room for the first event the watcher waits and does not read on.
    let (sender, mut events) = mpsc::channel(1);
    sender.send(Event::Removed).await.unwrap();
    let modem = fake.modem.clone();
    let watcher = tokio::spawn(async move {
        let mut inbox = Inbox::default();
        watch(&modem, &listening, &mut inbox, &sender).await
    });
    let speaker = tokio::spawn(async move {
        let nothing = (MODEM, HashMap::<&str, Variant<'_>>::new(), [""; 0]);
        for _ in 0..500 {
            let signal = speaking.emit_signal(
                None::<&str>,
                PATH,
                PROPERTIES,
                "PropertiesChanged",
                &nothing,
            );
            // Nobody listens once the modem is gone.
            if signal.await.is_err() {
                break;
            }
        }
        speaking
    });
    sleep(BUNCH * 2).await;
    let status = timeout(Duration::from_secs(5), fake.modem.status()).await;
    assert!(matches!(status, Ok(Ok(Some(_)))));

    *fake.object.lock().unwrap() = None;
    let read = async { while events.recv().await.is_some() {} };
    timeout(Duration::from_secs(5), read).await.unwrap();
    assert_eq!(watcher.await.unwrap(), Ok(()));
    drop(speaker.await.unwrap());
}
