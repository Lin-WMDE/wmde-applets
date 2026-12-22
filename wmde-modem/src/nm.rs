// SPDX-License-Identifier: GPL-3.0-only

//! The data connection of a modem that ModemManager drives: NetworkManager makes it, by a `gsm`
//! profile. Switching it off leaves the modem itself on, so messages and USSD go on working,
//! which they would not with the switch for all mobile modems.

use std::collections::HashMap;

use zbus::{MatchRule, OwnedObjectPath, OwnedVariant, Proxy, Variant};

use crate::{Data, Error};

const BUS: &str = "org.freedesktop.NetworkManager";
const ROOT: &str = "/org/freedesktop/NetworkManager";
const MANAGER: &str = "org.freedesktop.NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

type Settings = HashMap<String, HashMap<String, OwnedVariant>>;

/// The network device of the modem with the profiles it can come online by.
struct Device {
    path: OwnedObjectPath,
    /// The connection that is up or coming up.
    active: Option<OwnedObjectPath>,
    /// The one in use first, then the one used last.
    profiles: Vec<Profile>,
}

struct Profile {
    path: OwnedObjectPath,
    settings: Settings,
}

impl Profile {
    fn autoconnect(&self) -> bool {
        self.flag("connection", "autoconnect").unwrap_or(true)
    }

    fn home_only(&self) -> bool {
        self.flag("gsm", "home-only").unwrap_or(false)
    }

    fn flag(&self, section: &str, key: &str) -> Option<bool> {
        bool::try_from(self.settings.get(section)?.get(key)?.try_clone().ok()?).ok()
    }

    /// When it was last up, in seconds.
    fn used(&self) -> u64 {
        self.settings
            .get("connection")
            .and_then(|section| section.get("timestamp")?.try_clone().ok())
            .and_then(|time| u64::try_from(time).ok())
            .unwrap_or_default()
    }

    /// Writes one flag. NetworkManager keeps the secrets, which are not among the settings it
    /// gives out.
    async fn set(
        &mut self,
        connection: &zbus::Connection,
        section: &str,
        key: &str,
        value: bool,
    ) -> Result<(), Error> {
        let value = OwnedVariant::try_from(Variant::from(value)).map_err(Error::from)?;
        self.settings
            .entry(section.to_owned())
            .or_default()
            .insert(key.to_owned(), value);
        let profile = proxy(connection, self.path.as_str(), PROFILE).await?;
        Ok(profile.call("Update", &(&self.settings,)).await?)
    }
}

/// What the user allows; nothing while there is no profile for the modem.
pub(crate) async fn data(connection: &zbus::Connection, modem: &str) -> Option<Data> {
    let device = device(connection, modem).await.ok()??;
    let profile = device.profiles.first()?;
    Some(Data {
        on: device.active.is_some() || device.profiles.iter().any(Profile::autoconnect),
        roaming: !profile.home_only(),
    })
}

/// Connects or disconnects now, and writes the choice down for the next time.
pub(crate) async fn set_data(
    connection: &zbus::Connection,
    modem: &str,
    on: bool,
) -> Result<(), Error> {
    let mut device = device(connection, modem).await?.ok_or(Error::Unsupported)?;
    if on {
        let profile = device.profiles.first_mut().ok_or(Error::Unsupported)?;
        if !profile.autoconnect() {
            profile
                .set(connection, "connection", "autoconnect", true)
                .await?;
        }
        if device.active.is_none() {
            activate(connection, &device).await?;
        }
        return Ok(());
    }
    // Any profile left would bring the modem online again.
    for profile in &mut device.profiles {
        if profile.autoconnect() {
            profile
                .set(connection, "connection", "autoconnect", false)
                .await?;
        }
    }
    disconnect(connection, &device).await
}

/// `abroad`: the modem is in a foreign network right now.
pub(crate) async fn set_roaming(
    connection: &zbus::Connection,
    modem: &str,
    allowed: bool,
    abroad: bool,
) -> Result<(), Error> {
    let mut device = device(connection, modem).await?.ok_or(Error::Unsupported)?;
    for profile in &mut device.profiles {
        if profile.home_only() == allowed {
            profile
                .set(connection, "gsm", "home-only", !allowed)
                .await?;
        }
    }
    let profile = device.profiles.first().ok_or(Error::Unsupported)?;
    match (allowed, abroad, &device.active) {
        // The profile is only looked at when a connection is made.
        (false, true, Some(_)) => disconnect(connection, &device).await,
        (true, true, None) if profile.autoconnect() => activate(connection, &device).await,
        _ => Ok(()),
    }
}

async fn activate(connection: &zbus::Connection, device: &Device) -> Result<(), Error> {
    let profile = device.profiles.first().ok_or(Error::Unsupported)?;
    let nothing = OwnedObjectPath::default();
    let _: OwnedObjectPath = proxy(connection, ROOT, MANAGER)
        .await?
        .call(
            "ActivateConnection",
            &(&profile.path, &device.path, &nothing),
        )
        .await?;
    Ok(())
}

async fn disconnect(connection: &zbus::Connection, device: &Device) -> Result<(), Error> {
    let Some(active) = &device.active else {
        return Ok(());
    };
    Ok(proxy(connection, ROOT, MANAGER)
        .await?
        .call("DeactivateConnection", &(active,))
        .await?)
}

async fn device(connection: &zbus::Connection, modem: &str) -> Result<Option<Device>, Error> {
    let manager = proxy(connection, ROOT, MANAGER).await?;
    let paths: Vec<OwnedObjectPath> = manager.call("GetDevices", &()).await?;
    for path in paths {
        let device = proxy(connection, path.as_str(), DEVICE).await?;
        // The device of a modem is named after the modem.
        if device.get_property::<String>("Udi").await? != modem {
            continue;
        }
        let active: OwnedObjectPath = device.get_property("ActiveConnection").await?;
        let active = (active.as_str() != "/").then_some(active);
        let mut available: Vec<OwnedObjectPath> =
            device.get_property("AvailableConnections").await?;
        let mut in_use = None;
        if let Some(active) = &active {
            let active = proxy(connection, active.as_str(), ACTIVE).await?;
            let profile: OwnedObjectPath = active.get_property("Connection").await?;
            if !available.contains(&profile) {
                available.push(profile.clone());
            }
            in_use = Some(profile);
        }
        let mut profiles = Vec::new();
        for path in available {
            let profile = proxy(connection, path.as_str(), PROFILE).await?;
            let settings: Settings = profile.call("GetSettings", &()).await?;
            profiles.push(Profile { path, settings });
        }
        profiles.sort_by_key(|profile| {
            let used = std::cmp::Reverse(profile.used());
            (in_use.as_ref() != Some(&profile.path), used)
        });
        return Ok(Some(Device {
            path,
            active,
            profiles,
        }));
    }
    Ok(None)
}

/// The signals after which [`data`] may have changed.
pub(crate) fn rules() -> zbus::Result<[MatchRule<'static>; 2]> {
    let signal = || {
        MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BUS)
    };
    Ok([
        signal().interface(DEVICE).member("StateChanged").build()?,
        signal().interface(PROFILE).member("Updated").build()?,
    ])
}

async fn proxy<'a>(
    connection: &zbus::Connection,
    path: &'a str,
    interface: &'static str,
) -> zbus::Result<Proxy<'a>> {
    crate::proxy(connection, BUS, path, interface).await
}

#[cfg(test)]
mod tests;
