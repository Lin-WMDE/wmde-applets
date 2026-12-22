// SPDX-License-Identifier: GPL-3.0-only

//! Finds the modem and keeps to it until it is gone.
//!
//! Nothing is polled while there is no modem: the search starts over when ModemManager or
//! NetworkManager say that something has changed.

use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use futures_util::stream::{BoxStream, SelectAll, StreamExt};
use tokio::sync::mpsc::Sender;
use tokio::time::sleep;
use zbus::{MatchRule, MessageStream};

use crate::{Backend, Error, Event, Inbox, Modem, Need, Status, hilink, mm};

const NETWORK_MANAGER: &str = "org.freedesktop.NetworkManager";

/// A stick gets its address a moment before its web server is ready.
const SETTLE: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(5);
const ATTEMPTS: u32 = 4;

/// A stick is asked for new messages every time and for its state every second time.
const POLL: Duration = Duration::from_secs(5);
/// It is gone after this many requests without an answer.
const LOST: u32 = 3;

/// Reports the modem to `events`, one at a time, for as long as someone listens. A modem that
/// ModemManager runs comes before a HiLink stick.
pub async fn watch(events: Sender<Event>) {
    let mut inbox = Inbox::default();
    while !events.is_closed() {
        if let Err(err) = search(&mut inbox, &events).await {
            tracing::debug!("modem search starts over: {err}");
        }
        sleep(RETRY).await;
    }
}

async fn search(inbox: &mut Inbox, events: &Sender<Event>) -> Result<(), Error> {
    let connection = zbus::Connection::system().await?;
    let listening = zbus::Connection::system().await?;
    let mut attempts = ATTEMPTS;
    loop {
        let mut changes = changes(&listening).await?;
        if let Some(modem) = mm::Modem::find(&connection).await {
            report(
                events,
                Event::Added(Modem(Backend::ModemManager(modem.clone()))),
            )
            .await?;
            // Nobody reads them while the modem is watched, see there.
            drop(changes);
            let result = mm::watch(&modem, &listening, inbox, events).await;
            inbox.close();
            report(events, Event::Removed).await?;
            result?;
            continue;
        }

        let sticks = sticks();
        for stick in &sticks {
            let Some(modem) = hilink::Modem::find(&stick.0, stick.1).await else {
                continue;
            };
            report(events, Event::Added(Modem(Backend::HiLink(modem.clone())))).await?;
            let result = tokio::select! {
                result = watch_stick(&modem, inbox, events) => result,
                () = gone(stick, &mut changes) => Ok(()),
            };
            inbox.close();
            report(events, Event::Removed).await?;
            result?;
            attempts = ATTEMPTS;
        }

        // A USB network card that is no stick is left alone until the next change.
        if !sticks.is_empty() && attempts > 0 {
            attempts -= 1;
            sleep(RETRY).await;
            continue;
        }
        changes.next().await.ok_or(Error::Unreachable)?;
        sleep(SETTLE).await;
        attempts = ATTEMPTS;
    }
}

async fn report(events: &Sender<Event>, event: Event) -> Result<(), Error> {
    events.send(event).await.map_err(|_| Error::Unreachable)
}

/// Yields when it is worth to look for a modem again.
async fn changes(connection: &zbus::Connection) -> zbus::Result<SelectAll<BoxStream<'static, ()>>> {
    let mut changes = SelectAll::new();
    let signal = || MatchRule::builder().msg_type(zbus::message::Type::Signal);

    changes.push(mm::signals(connection).await?.map(drop).boxed());
    for rule in [
        // ModemManager starts with the first modem or later than the session.
        signal()
            .sender("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .arg(0, mm::BUS)
            .build()?,
        // The connections of NetworkManager, the one through a stick among them.
        signal()
            .sender(NETWORK_MANAGER)
            .path("/org/freedesktop/NetworkManager")
            .member("PropertiesChanged")
            .build()?,
    ] {
        let stream = MessageStream::for_match_rule(rule, connection, None).await?;
        changes.push(stream.map(drop).boxed());
    }
    Ok(changes)
}

/// Returns once the route through the card of the stick is no longer there.
async fn gone(stick: &(String, Ipv4Addr), changes: &mut SelectAll<BoxStream<'static, ()>>) {
    while changes.next().await.is_some() {
        if !sticks().contains(stick) {
            return;
        }
    }
}

async fn watch_stick(
    modem: &hilink::Modem,
    inbox: &mut Inbox,
    events: &Sender<Event>,
) -> Result<(), Error> {
    let mut last: Option<Status> = None;
    let mut count = None;
    let mut fresh = false;
    let mut lost = 0;
    let mut look = true;
    loop {
        let mut result = Ok(());
        if look {
            let status = match modem.status().await {
                Err(Error::Needs(need @ Need::Password)) => Ok(Status {
                    need: Some(need),
                    ..Status::default()
                }),
                status => status,
            };
            match status {
                Ok(status) if last.as_ref() != Some(&status) => {
                    last = Some(status.clone());
                    report(events, Event::Status(status)).await?;
                }
                Ok(_) => {}
                Err(err) => result = Err(err),
            }
        }
        match modem.message_count().await {
            Ok(now) if fresh || count != Some(now) => {
                if let Ok(messages) = modem.messages().await {
                    // The parts of a long message come in one after the other and add to the
                    // same message, which does not change the count.
                    fresh = count.is_some_and(|before| before != now);
                    count = Some(now);
                    if inbox.is_closed() {
                        inbox.open(modem.owner().await);
                    }
                    for event in inbox.update(messages) {
                        report(events, event).await?;
                    }
                }
            }
            Ok(_) => {}
            Err(err) => result = Err(err),
        }

        // A stick that answers with an error is still there.
        lost = if result == Err(Error::Unreachable) {
            lost + 1
        } else {
            0
        };
        if lost == LOST {
            return Ok(());
        }
        look = tokio::select! {
            () = sleep(POLL) => !look,
            // Asked for from here: shown at once.
            () = modem.changed.notified() => {
                count = None;
                true
            }
        };
    }
}

/// The USB network cards with their gateways: a stick is one, with its web page at the address
/// of the gateway. The usual 192.168.8.1 may as well be a stranger in the local network, so
/// neither the address alone nor another card will do.
fn sticks() -> Vec<(String, Ipv4Addr)> {
    let routes = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    gateways(&routes)
        .filter(|(card, address)| address.is_private() && is_usb(card))
        .map(|(card, address)| (card.to_owned(), address))
        .collect()
}

fn is_usb(card: &str) -> bool {
    Path::new("/sys/class/net")
        .join(card)
        .join("device")
        .canonicalize()
        .is_ok_and(|device| {
            device
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with("usb"))
        })
}

/// The default routes in `/proc/net/route`: the card and the address of the gateway.
fn gateways(routes: &str) -> impl Iterator<Item = (&str, Ipv4Addr)> {
    routes.lines().skip(1).filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let card = fields.next()?;
        let destination = fields.next()?;
        let gateway = u32::from_str_radix(fields.next()?, 16).ok()?;
        // In the byte order of the machine.
        let gateway = Ipv4Addr::from(gateway.to_ne_bytes());
        (destination == "00000000" && !gateway.is_unspecified()).then_some((card, gateway))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_default_routes_name_a_gateway() {
        let routes = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            enp0s3\t00000000\t0206100A\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
            enx0c5b8f\t00000000\t0108A8C0\t0003\t0\t0\t101\t00000000\t0\t0\t0\n\
            enx0c5b8f\t0008A8C0\t00000000\t0001\t0\t0\t101\t00FFFFFF\t0\t0\t0\n\
            tun0\t00000000\t00000000\t0001\t0\t0\t50\t00000000\t0\t0\t0\n";
        let found: Vec<_> = gateways(routes).collect();
        assert_eq!(
            found,
            [
                ("enp0s3", Ipv4Addr::new(10, 16, 6, 2)),
                ("enx0c5b8f", Ipv4Addr::new(192, 168, 8, 1)),
            ]
        );
        assert_eq!(gateways("").count(), 0);
    }
}
