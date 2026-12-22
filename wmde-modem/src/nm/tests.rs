// SPDX-License-Identifier: GPL-3.0-only

//! Runs against a small NetworkManager at the other end of a socket, without a bus.

use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use zbus::{ObjectPath, interface};

use super::*;

const MODEM: &str = "/org/freedesktop/ModemManager1/Modem/0";
const OWN: &str = "/org/freedesktop/NetworkManager/Settings/1";
const SHIPPED: &str = "/org/freedesktop/NetworkManager/Settings/2";
const MODEM_DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/3";
const UP: &str = "/org/freedesktop/NetworkManager/ActiveConnection/7";

fn path(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path).unwrap()
}

fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).unwrap()
}

/// The profile the active connection is made of, and what was asked for.
#[derive(Default)]
struct Shared {
    active: Option<OwnedObjectPath>,
    profiles: HashMap<String, Settings>,
    calls: Vec<String>,
}

type State = Arc<Mutex<Shared>>;
type Settings2 = HashMap<String, OwnedVariant>;

struct Manager(State);

#[interface(name = "org.freedesktop.NetworkManager")]
impl Manager {
    fn get_devices(&self) -> Vec<OwnedObjectPath> {
        vec![
            path("/org/freedesktop/NetworkManager/Devices/1"),
            path(MODEM_DEVICE),
        ]
    }

    fn activate_connection(
        &self,
        profile: OwnedObjectPath,
        device: ObjectPath<'_>,
        _specific: ObjectPath<'_>,
    ) -> OwnedObjectPath {
        assert_eq!(device.as_str(), MODEM_DEVICE);
        let mut state = self.0.lock().unwrap();
        state.calls.push(format!("up {}", profile.as_str()));
        state.active = Some(profile);
        path(UP)
    }

    fn deactivate_connection(&self, active: ObjectPath<'_>) {
        assert_eq!(active.as_str(), UP);
        let mut state = self.0.lock().unwrap();
        state.calls.push("down".into());
        state.active = None;
    }
}

struct FakeDevice(State, &'static str);

#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl FakeDevice {
    #[zbus(property)]
    fn udi(&self) -> String {
        self.1.into()
    }

    #[zbus(property)]
    fn active_connection(&self) -> OwnedObjectPath {
        let up = self.0.lock().unwrap().active.is_some();
        path(if up { UP } else { "/" })
    }

    #[zbus(property)]
    fn available_connections(&self) -> Vec<OwnedObjectPath> {
        let state = self.0.lock().unwrap();
        state.profiles.keys().map(|key| path(key)).collect()
    }
}

struct Active(State);

#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property)]
    fn connection(&self) -> OwnedObjectPath {
        self.0.lock().unwrap().active.clone().unwrap()
    }
}

struct FakeProfile(State, &'static str);

#[interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl FakeProfile {
    fn get_settings(&self) -> Settings {
        self.0.lock().unwrap().profiles[self.1].clone()
    }

    fn update2(&self, settings: Settings, flags: u32, _args: Settings2) -> Settings2 {
        assert_eq!(flags & TO_DISK, TO_DISK);
        let held = if flags & BLOCK_AUTOCONNECT == 0 {
            ""
        } else {
            " held"
        };
        let mut state = self.0.lock().unwrap();
        state.profiles.insert(self.1.into(), settings);
        state.calls.push(format!("update {}{held}", self.1));
        Settings2::new()
    }
}

/// `own` is a profile the user has made and used, next to the one that comes with the system.
async fn fake(own: bool) -> (zbus::Connection, zbus::Connection, State) {
    let profile = |id: &str, timestamp: u64| -> Settings {
        HashMap::from([
            (
                "connection".to_owned(),
                HashMap::from([
                    ("id".to_owned(), variant(id)),
                    ("timestamp".to_owned(), variant(timestamp)),
                ]),
            ),
            (
                "gsm".to_owned(),
                HashMap::from([("home-only".to_owned(), variant(true))]),
            ),
        ])
    };
    let state = State::default();
    {
        let mut state = state.lock().unwrap();
        let shipped = profile("Mobile broadband", 0);
        state.profiles.insert(SHIPPED.into(), shipped);
        if own {
            state
                .profiles
                .insert(OWN.into(), profile("Own", 1_797_000_000));
        }
    }
    let (ours, theirs) = UnixStream::pair().unwrap();
    let server = zbus::connection::Builder::unix_stream(theirs)
        .server(zbus::Guid::generate())
        .p2p()
        .serve_at(ROOT, Manager(state.clone()))
        .serve_at(
            "/org/freedesktop/NetworkManager/Devices/1",
            FakeDevice(state.clone(), "/sys/devices/virtual/net/lo"),
        )
        .serve_at(MODEM_DEVICE, FakeDevice(state.clone(), MODEM))
        .serve_at(UP, Active(state.clone()))
        .serve_at(OWN, FakeProfile(state.clone(), OWN))
        .serve_at(SHIPPED, FakeProfile(state.clone(), SHIPPED));
    let client = zbus::connection::Builder::unix_stream(ours).p2p();
    let (server, client) = tokio::try_join!(server.build(), client.build()).unwrap();
    (client, server, state)
}

fn calls(state: &State) -> Vec<String> {
    std::mem::take(&mut state.lock().unwrap().calls)
}

#[tokio::test]
async fn the_switch_connects_and_remembers() {
    let (client, _server, state) = fake(false).await;
    let data = || async { data(&client, MODEM).await.unwrap() };
    // Online by itself, and not abroad: what the shipped profile says.
    assert_eq!(
        data().await,
        Data {
            on: true,
            roaming: false
        }
    );

    set_data(&client, MODEM, true).await.unwrap();
    assert_eq!(calls(&state), [format!("up {SHIPPED}")]);

    set_data(&client, MODEM, false).await.unwrap();
    assert_eq!(calls(&state), [format!("update {SHIPPED}"), "down".into()]);
    assert_eq!(
        data().await,
        Data {
            on: false,
            roaming: false
        }
    );
    // The rest of the profile is as it was.
    let id = state.lock().unwrap().profiles[SHIPPED]["connection"]["id"].clone();
    assert_eq!(id, variant("Mobile broadband"));

    set_data(&client, MODEM, true).await.unwrap();
    assert_eq!(
        calls(&state),
        [format!("up {SHIPPED}"), format!("update {SHIPPED}")]
    );
    assert_eq!(
        data().await,
        Data {
            on: true,
            roaming: false
        }
    );
}

#[tokio::test]
async fn every_profile_is_switched_off_and_the_last_used_one_on() {
    let (client, _server, state) = fake(true).await;
    set_data(&client, MODEM, false).await.unwrap();
    let mut off = calls(&state);
    off.sort();
    assert_eq!(off, [format!("update {OWN}"), format!("update {SHIPPED}")]);

    set_data(&client, MODEM, true).await.unwrap();
    assert_eq!(
        calls(&state),
        [format!("up {OWN}"), format!("update {OWN}")]
    );
}

#[tokio::test]
async fn roaming_takes_effect_abroad_at_once() {
    let (client, _server, state) = fake(false).await;
    // At home it is only written down.
    set_roaming(&client, MODEM, true, false).await.unwrap();
    assert_eq!(calls(&state), [format!("update {SHIPPED}")]);
    assert_eq!(
        data(&client, MODEM).await,
        Some(Data {
            on: true,
            roaming: true
        })
    );

    set_roaming(&client, MODEM, true, true).await.unwrap();
    assert_eq!(calls(&state), [format!("up {SHIPPED}")]);
    set_roaming(&client, MODEM, false, true).await.unwrap();
    let held = format!("update {SHIPPED} held");
    let up = format!("up {SHIPPED}");
    assert_eq!(calls(&state), ["down".into(), held.clone(), up.clone()]);
    // The modem refuses.
    state.lock().unwrap().active = None;

    // NetworkManager is not to connect by itself just before we ask it to.
    set_roaming(&client, MODEM, true, true).await.unwrap();
    assert_eq!(calls(&state), [held, up]);

    // Not against a data switch that is off.
    set_data(&client, MODEM, false).await.unwrap();
    set_roaming(&client, MODEM, false, true).await.unwrap();
    calls(&state);
    set_roaming(&client, MODEM, true, true).await.unwrap();
    assert_eq!(calls(&state), [format!("update {SHIPPED}")]);
}

#[tokio::test]
async fn a_modem_without_a_device_has_nothing_to_switch() {
    let (client, _server, _state) = fake(false).await;
    let other = "/org/freedesktop/ModemManager1/Modem/5";
    assert_eq!(data(&client, other).await, None);
    assert_eq!(
        set_data(&client, other, true).await,
        Err(Error::Unsupported)
    );
}
