// SPDX-License-Identifier: GPL-3.0-only

//! A plain notification for every new message.

use std::collections::HashMap;

use tokio::sync::OnceCell;
use wmde_modem::Sms;
use zbus::Variant;
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};

use crate::fl;

/// There is an applet for every panel, on every screen, and each of them sees the message. The
/// one that owns this name tells about it; the others wait in the queue for the name.
const NAME: &str = "fun.wmde.AppletModem.Notifier";

static CONNECTION: OnceCell<zbus::Connection> = OnceCell::const_new();

/// Gets in the queue, or notices to be first in it.
pub async fn is_ours() -> zbus::Result<bool> {
    let connection = CONNECTION
        .get_or_try_init(zbus::Connection::session)
        .await?;
    let bus = DBusProxy::new(connection).await?;
    let reply = bus
        .request_name(NAME.try_into()?, RequestNameFlags::empty())
        .await?;
    Ok(matches!(
        reply,
        RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner
    ))
}

pub async fn message(sms: Sms) -> zbus::Result<()> {
    if !is_ours().await? {
        return Ok(());
    }
    let connection = CONNECTION
        .get_or_try_init(zbus::Connection::session)
        .await?;
    let hints: HashMap<&str, Variant<'_>> = HashMap::from([
        ("desktop-entry", "fun.wmde.AppletModem".into()),
        ("category", "im.received".into()),
        ("sound-name", "message-new-instant".into()),
    ]);
    connection
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                fl!("modem"),
                0u32,
                "mail-unread-symbolic",
                fl!("sms-from", from = sms.from.as_str()),
                escaped(&sms.text),
                Vec::<&str>::new(),
                hints,
                -1i32,
            ),
        )
        .await?;
    Ok(())
}

/// The body of a notification is markup.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_message_is_not_markup() {
        assert_eq!(
            super::escaped("1 < 2 & <b>3</b>"),
            "1 &lt; 2 &amp; &lt;b&gt;3&lt;/b&gt;"
        );
    }
}
