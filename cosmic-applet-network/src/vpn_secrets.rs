// SPDX-License-Identifier: GPL-3.0-or-later

//! Which secrets a VPN prompt asks for, and what each field is called.
//!
//! NetworkManager names the secret keys only when the plugin asks interactively
//! (`SecretsRequired`): the hints then list the keys plus an `x-vpn-message:` text.
//! The ordinary request after the plugin's `NeedSecrets` carries no hints at all, so the
//! keys come from the profile: every `<key>-flags` entry of `vpn.data` that leaves the
//! secret to an agent or to the user.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// `NMSettingSecretFlags`.
const AGENT_OWNED: u32 = 0x1;
const NOT_SAVED: u32 = 0x2;
const NOT_REQUIRED: u32 = 0x4;

const MESSAGE_HINT: &str = "x-vpn-message:";

const L2TP: &str = "org.freedesktop.NetworkManager.l2tp";
const SSTP: &str = "org.freedesktop.NetworkManager.sstp";
const STRONGSWAN: &str = "org.freedesktop.NetworkManager.strongswan";

/// What a secret is, for the caption of its field. Also the order of the fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SecretKind {
    /// The 802.1x identity, when the profile has none.
    User,
    Password,
    PreSharedKey,
    KeyPassword,
    Pin,
    ProxyPassword,
    Other,
}

/// One GetSecrets request for a VPN, as the prompt shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompt {
    /// The plugin's own text, from the `x-vpn-message:` hint.
    pub message: Option<String>,
    /// The secret keys, one field each, in display order.
    pub secrets: Vec<(String, SecretKind)>,
}

/// Builds the prompt from the request hints and the profile's `vpn.data`.
pub fn prompt(service_type: &str, hints: &[String], data: &HashMap<String, String>) -> Prompt {
    let mut message = None;
    let mut keys = Vec::new();
    for hint in hints {
        if let Some(text) = hint.strip_prefix(MESSAGE_HINT) {
            message = Some(text.to_owned());
        } else if !hint.is_empty() && !hint.starts_with("x-") {
            keys.push(hint.clone());
        }
    }

    if keys.is_empty() {
        keys = data
            .iter()
            .filter_map(|(name, flags)| {
                let key = name.strip_suffix("-flags")?;
                let flags: u32 = flags.trim().parse().ok()?;
                (flags & (AGENT_OWNED | NOT_SAVED) != 0
                    && flags & NOT_REQUIRED == 0
                    && in_use(service_type, key, data))
                .then(|| key.to_owned())
            })
            .collect();
    }

    if keys.is_empty() {
        keys.push("password".to_owned());
    }

    let mut secrets: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let kind = kind(service_type, &key, data);
            (key, kind)
        })
        .collect();
    secrets.sort_by(|(a, a_kind), (b, b_kind)| (a_kind, a).cmp(&(b_kind, b)));
    secrets.dedup_by(|(a, _), (b, _)| a == b);

    Prompt { message, secrets }
}

/// Whether the profile's way of signing in uses this secret at all. A profile may carry
/// flags for the secrets of a sign-in method it does not use; those get no field.
fn in_use(service_type: &str, key: &str, data: &HashMap<String, String>) -> bool {
    let get = |name: &str| data.get(name).map(String::as_str);

    match service_type {
        L2TP => {
            let user_tls = get("user-auth-type") == Some("tls");
            let ipsec = get("ipsec-enabled") == Some("yes");
            let machine_tls = get("machine-auth-type") == Some("tls");
            match key {
                "password" => !user_tls,
                "user-certpass" => user_tls,
                "ipsec-psk" => ipsec && !machine_tls,
                "machine-certpass" => ipsec && machine_tls,
                _ => true,
            }
        }
        SSTP => {
            let tls = get("connection-type") == Some("tls");
            match key {
                "password" => !tls,
                "tls-user-key-secret" => tls,
                "proxy-password" => get("proxy-server").is_some_and(|server| !server.is_empty()),
                _ => true,
            }
        }
        STRONGSWAN => {
            let method = get("method").unwrap_or_default();
            let certificate = matches!(
                method,
                "cert" | "eap-tls" | "key" | "agent" | "smartcard" | "cert-eap"
            );
            let source = get("cert-source").unwrap_or(method);
            match key {
                "password" => matches!(method, "eap" | "psk" | "cert-eap"),
                "userkey-password" => certificate && !matches!(source, "agent" | "smartcard"),
                "pin" => certificate && source == "smartcard",
                // The socket of the user's ssh-agent: nothing a person types.
                "agent" => false,
                _ => true,
            }
        }
        _ => true,
    }
}

fn kind(service_type: &str, key: &str, data: &HashMap<String, String>) -> SecretKind {
    match key {
        // strongSwan keeps the pre-shared key in its password secret.
        "password"
            if service_type == STRONGSWAN && data.get("method").is_some_and(|m| m == "psk") =>
        {
            SecretKind::PreSharedKey
        }
        "password" | "Xauth password" => SecretKind::Password,
        "ipsec-psk" | "IPSec secret" => SecretKind::PreSharedKey,
        "user-certpass"
        | "machine-certpass"
        | "userkey-password"
        | "tls-user-key-secret"
        | "cert-pass" => SecretKind::KeyPassword,
        "pin" => SecretKind::Pin,
        "proxy-password" | "http-proxy-password" => SecretKind::ProxyPassword,
        _ => SecretKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn keys(prompt: &Prompt) -> Vec<&str> {
        prompt.secrets.iter().map(|(key, _)| key.as_str()).collect()
    }

    #[test]
    fn hints_name_the_keys_and_carry_the_message() {
        let hints = [
            "challenge-response".to_owned(),
            "x-vpn-message:Enter the code".to_owned(),
        ];
        let prompt = prompt("org.freedesktop.NetworkManager.openvpn", &hints, &data(&[]));
        assert_eq!(prompt.message.as_deref(), Some("Enter the code"));
        assert_eq!(
            prompt.secrets,
            [("challenge-response".to_owned(), SecretKind::Other)]
        );
    }

    #[test]
    fn l2tp_ipsec_without_hints_asks_password_and_psk() {
        let data = data(&[
            ("gateway", "vpn.example.org"),
            ("ipsec-enabled", "yes"),
            ("password-flags", "2"),
            ("ipsec-psk-flags", "2"),
            ("machine-certpass-flags", "2"),
            ("user-certpass-flags", "1"),
        ]);
        let prompt = prompt(L2TP, &[], &data);
        assert_eq!(prompt.message, None);
        assert_eq!(
            prompt.secrets,
            [
                ("password".to_owned(), SecretKind::Password),
                ("ipsec-psk".to_owned(), SecretKind::PreSharedKey),
            ]
        );
    }

    #[test]
    fn a_stored_or_optional_secret_gets_no_field() {
        let stored_psk = data(&[
            ("ipsec-enabled", "yes"),
            ("password-flags", "1"),
            ("ipsec-psk-flags", "0"),
        ]);
        assert_eq!(keys(&prompt(L2TP, &[], &stored_psk)), ["password"]);

        let optional_password = data(&[
            ("ipsec-enabled", "yes"),
            ("password-flags", "6"),
            ("ipsec-psk-flags", "2"),
        ]);
        assert_eq!(keys(&prompt(L2TP, &[], &optional_password)), ["ipsec-psk"]);
    }

    #[test]
    fn l2tp_certificates_ask_for_the_key_passwords() {
        let data = data(&[
            ("user-auth-type", "tls"),
            ("ipsec-enabled", "yes"),
            ("machine-auth-type", "tls"),
            ("password-flags", "2"),
            ("user-certpass-flags", "2"),
            ("ipsec-psk-flags", "2"),
            ("machine-certpass-flags", "2"),
        ]);
        let prompt = prompt(L2TP, &[], &data);
        assert_eq!(keys(&prompt), ["machine-certpass", "user-certpass"]);
        assert!(
            prompt
                .secrets
                .iter()
                .all(|(_, kind)| *kind == SecretKind::KeyPassword)
        );
    }

    #[test]
    fn sstp_asks_the_proxy_password_only_with_a_proxy() {
        let flags = [("password-flags", "2"), ("proxy-password-flags", "2")];
        assert_eq!(keys(&prompt(SSTP, &[], &data(&flags))), ["password"]);

        let mut with_proxy = data(&flags);
        with_proxy.insert("proxy-server".to_owned(), "proxy.example.org".to_owned());
        let prompt = prompt(SSTP, &[], &with_proxy);
        assert_eq!(
            prompt.secrets,
            [
                ("password".to_owned(), SecretKind::Password),
                ("proxy-password".to_owned(), SecretKind::ProxyPassword),
            ]
        );
    }

    #[test]
    fn strongswan_follows_its_method() {
        let psk = data(&[("method", "psk"), ("password-flags", "2")]);
        assert_eq!(
            prompt(STRONGSWAN, &[], &psk).secrets,
            [("password".to_owned(), SecretKind::PreSharedKey)]
        );

        let smartcard = data(&[
            ("method", "cert"),
            ("cert-source", "smartcard"),
            ("pin-flags", "2"),
            ("userkey-password-flags", "2"),
            ("password-flags", "2"),
        ]);
        assert_eq!(
            prompt(STRONGSWAN, &[], &smartcard).secrets,
            [("pin".to_owned(), SecretKind::Pin)]
        );

        let agent = data(&[
            ("method", "cert"),
            ("cert-source", "agent"),
            ("agent-flags", "1"),
        ]);
        assert_eq!(keys(&prompt(STRONGSWAN, &[], &agent)), ["password"]);
    }

    #[test]
    fn nothing_to_go_by_falls_back_to_the_password() {
        assert_eq!(
            prompt(
                "org.freedesktop.NetworkManager.openconnect",
                &[],
                &data(&[])
            )
            .secrets,
            [("password".to_owned(), SecretKind::Password)]
        );
    }
}
