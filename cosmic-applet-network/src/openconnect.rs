// SPDX-License-Identifier: GPL-3.0-or-later

//! Signing in to an OpenConnect VPN without the plugin's own auth dialog.
//!
//! `openconnect --authenticate` runs with pipes: every question it asks on stderr goes to the
//! applet, every answer goes back on stdin, and the lines it prints on stdout at the end are
//! the secrets NetworkManager-openconnect connects with.

use std::{collections::HashMap, process::Stdio, time::Duration};

use async_fn_stream::StreamEmitter;
use cosmic::cosmic_config::{Config, ConfigGet, ConfigSet};
use futures::{Stream, StreamExt, channel::mpsc::UnboundedReceiver};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

pub const SERVICE: &str = "org.freedesktop.NetworkManager.openconnect";
/// `user.data` keys of the profile.
pub const USER_KEY: &str = "fun.wmde.openconnect-user";
pub const SERVERCERT_KEY: &str = "fun.wmde.openconnect-servercert";

/// Applet config key: profile UUID to the trusted pin, for profiles this user may not change.
const SERVERCERTS_CONFIG_KEY: &str = "openconnect_servercerts";

/// Opens the single sign-on page of an AnyConnect server in the user's browser.
const BROWSER: &str = "/usr/bin/wmde-openconnect-browser";
/// A partial stderr line that stays this long without more output is a question.
const QUESTION_IDLE: Duration = Duration::from_millis(150);
const CERTIFICATE_QUESTION: &str = "Enter 'yes' to accept, 'no' to abort; anything else to view:";
/// Lines of stderr kept for the error text of a failed sign-in.
const ERROR_LINES: usize = 3;

/// What `openconnect` waits for on stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// A form field; `label` is the server's own caption.
    Text { label: String, hidden: bool },
    /// A list such as the login group; the answer is one of `choices`.
    Choice { label: String, choices: Vec<String> },
    /// The server certificate failed verification; the answer is `yes` or `no`.
    Certificate {
        host: String,
        reason: String,
        pin: String,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    /// `context` holds the lines printed since the previous answer, such as "Login failed.".
    Question {
        context: Vec<String>,
        question: Question,
    },
    /// The secrets for NetworkManager, or the error text.
    Finished(Result<HashMap<String, String>, String>),
}

/// The `openconnect` arguments for a profile, or `None` when it names no server.
pub fn args(data: &HashMap<String, String>, user: Option<&str>) -> Option<Vec<String>> {
    let gateway = data.get("gateway").filter(|gateway| !gateway.is_empty())?;
    let protocol = match data.get("protocol").map(String::as_str) {
        Some("juniper") => "nc",
        Some(protocol) if !protocol.is_empty() => protocol,
        _ => "anyconnect",
    };

    let mut args = vec![
        "--authenticate".to_owned(),
        "--quiet".to_owned(),
        format!("--protocol={protocol}"),
    ];
    if let Some(user) = user.filter(|user| !user.is_empty()) {
        args.push(format!("--user={user}"));
    }
    for (key, option) in [
        ("cacert", "--cafile"),
        ("usercert", "--certificate"),
        ("userkey", "--sslkey"),
        ("proxy", "--proxy"),
        ("useragent", "--useragent"),
        ("reported_os", "--os"),
    ] {
        if let Some(value) = data.get(key).filter(|value| !value.is_empty()) {
            args.push(format!("{option}={value}"));
        }
    }
    if protocol == "anyconnect" {
        args.push(format!("--external-browser={BROWSER}"));
    }
    args.push("--".to_owned());
    args.push(gateway.clone());
    Some(args)
}

/// The server certificate pin the user trusted for this profile: the profile's own
/// `user.data` first, then this user's applet config.
pub fn servercert(uuid: &str, user_data: &HashMap<String, String>) -> Option<String> {
    user_data
        .get(SERVERCERT_KEY)
        .filter(|pin| !pin.is_empty())
        .cloned()
        .or_else(|| stored_servercerts().remove(uuid))
}

/// Keeps a trusted pin in the profile. When NetworkManager does not let this user change the
/// profile without an administrator password, the pin goes to this user's applet config.
pub async fn remember_servercert(uuid: String, pin: String) {
    let Err(e) = write_profile_servercert(&uuid, &pin).await else {
        return;
    };
    tracing::info!("server certificate of {uuid} kept in the applet config: {e}");
    let mut pins = stored_servercerts();
    pins.insert(uuid, pin);
    match applet_config() {
        Some(config) => {
            if let Err(e) = config.set(SERVERCERTS_CONFIG_KEY, pins) {
                tracing::warn!("keeping the server certificate failed: {e}");
            }
        }
        None => tracing::warn!("keeping the server certificate failed: no applet config"),
    }
}

async fn write_profile_servercert(uuid: &str, pin: &str) -> Result<(), String> {
    use nmrs::raw::zvariant::{OwnedValue, Value};

    let nm = nmrs::NetworkManager::new()
        .await
        .map_err(|e| e.to_string())?;
    let mut settings = nm
        .get_saved_connection_raw(uuid)
        .await
        .map_err(|e| e.to_string())?;
    let mut user_data: HashMap<String, String> = settings
        .remove("user")
        .and_then(|mut user| user.remove("data"))
        .and_then(|data| HashMap::try_from(data).ok())
        .unwrap_or_default();
    user_data.insert(SERVERCERT_KEY.to_owned(), pin.to_owned());
    let data = OwnedValue::try_from(Value::from(user_data)).map_err(|e| e.to_string())?;

    let mut patch = nmrs::SettingsPatch::default();
    patch.raw_overlay = Some(HashMap::from([(
        "user".to_owned(),
        HashMap::from([("data".to_owned(), data)]),
    )]));
    // The call does not allow interactive authorization: where polkit would ask for a
    // password, NetworkManager refuses instead.
    nm.update_saved_connection(uuid, patch)
        .await
        .map_err(|e| e.to_string())
}

fn applet_config() -> Option<Config> {
    Config::new(crate::config::APP_ID, 1).ok()
}

fn stored_servercerts() -> HashMap<String, String> {
    applet_config()
        .and_then(|config| config.get(SERVERCERTS_CONFIG_KEY).ok())
        .unwrap_or_default()
}

/// Reads the question from the unfinished stderr line and the lines before it.
pub fn question(context: &[String], pending: &str) -> Question {
    if pending.trim_end() == CERTIFICATE_QUESTION {
        let find = |parse: fn(&str) -> Option<&str>| {
            context
                .iter()
                .rev()
                .find_map(|line| parse(line.trim()))
                .unwrap_or_default()
                .to_owned()
        };
        return Question::Certificate {
            host: find(|line| {
                line.strip_prefix("Certificate from VPN server \"")?
                    .strip_suffix("\" failed verification.")
            }),
            reason: find(|line| line.strip_prefix("Reason: ")),
            pin: find(|line| line.strip_prefix("--servercert ")),
        };
    }

    if let Some((label, choices)) = pending
        .trim_end()
        .strip_suffix("]:")
        .and_then(|body| body.rsplit_once(" ["))
    {
        return Question::Choice {
            label: label.trim().to_owned(),
            choices: choices.split('|').map(str::to_owned).collect(),
        };
    }

    let label = pending.trim().to_owned();
    Question::Text {
        hidden: hides_answer(&label),
        label,
    }
}

/// A pipe does not tell a password field from a text field, so the caption decides; an
/// unknown caption keeps the answer hidden.
fn hides_answer(label: &str) -> bool {
    let label = label.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| label.contains(word));
    has(&["pass", "pin", "code", "token", "secret", "otp", "challenge"])
        || !has(&[
            "user", "name", "login", "group", "realm", "domain", "gateway", "mail",
        ])
}

/// The NetworkManager secrets from the `KEY='value'` lines `--authenticate` prints.
pub fn secrets(stdout: &str) -> Option<HashMap<String, String>> {
    let values: HashMap<&str, &str> = stdout
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let value = value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
                .unwrap_or(value);
            Some((key.trim(), value))
        })
        .collect();

    let cookie = values.get("COOKIE").filter(|cookie| !cookie.is_empty())?;
    let gateway = values
        .get("CONNECT_URL")
        .or_else(|| values.get("HOST"))
        .filter(|gateway| !gateway.is_empty())?;
    let gwcert = values.get("FINGERPRINT").filter(|pin| !pin.is_empty())?;

    let mut secrets = HashMap::from([
        ("cookie".to_owned(), (*cookie).to_owned()),
        ("gateway".to_owned(), (*gateway).to_owned()),
        ("gwcert".to_owned(), (*gwcert).to_owned()),
    ]);
    if let Some(resolve) = values.get("RESOLVE").filter(|resolve| !resolve.is_empty()) {
        secrets.insert("resolve".to_owned(), (*resolve).to_owned());
    }
    Some(secrets)
}

/// Runs one sign-in. The stream ends with [`Event::Finished`]; closing `answers` stops
/// `openconnect`.
pub fn run(args: Vec<String>, answers: UnboundedReceiver<String>) -> impl Stream<Item = Event> {
    async_fn_stream::fn_stream(move |emitter| async move {
        let result = drive(args, answers, &emitter).await;
        emitter.emit(Event::Finished(result)).await;
    })
}

async fn drive(
    args: Vec<String>,
    mut answers: UnboundedReceiver<String>,
    emitter: &StreamEmitter<Event>,
) -> Result<HashMap<String, String>, String> {
    let mut child = Command::new("openconnect")
        .args(&args)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("openconnect: {e}"))?;
    let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("openconnect: no pipes".to_owned());
    };

    let mut out = Vec::new();
    let mut err_buf = [0u8; 4096];
    let mut out_buf = [0u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    let mut context: Vec<String> = Vec::new();
    let mut last_lines: Vec<String> = Vec::new();
    let (mut stderr_open, mut stdout_open, mut answers_open) = (true, true, true);
    let mut asked = false;
    let mut cancelled = false;

    while stderr_open || stdout_open {
        let waiting = !pending.is_empty() && !asked;
        tokio::select! {
            read = stderr.read(&mut err_buf), if stderr_open => match read {
                Ok(0) | Err(_) => stderr_open = false,
                Ok(n) => {
                    pending.extend_from_slice(&err_buf[..n]);
                    while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = pending.drain(..=end).collect();
                        let line = String::from_utf8_lossy(&line).trim().to_owned();
                        if !line.is_empty() {
                            push_last(&mut last_lines, &line);
                            context.push(line);
                        }
                    }
                    asked = false;
                }
            },
            read = stdout.read(&mut out_buf), if stdout_open => match read {
                Ok(0) | Err(_) => stdout_open = false,
                Ok(n) => out.extend_from_slice(&out_buf[..n]),
            },
            () = tokio::time::sleep(QUESTION_IDLE), if waiting => {
                let text = String::from_utf8_lossy(&pending).into_owned();
                let question = question(&context, &text);
                pending.clear();
                asked = true;
                emitter
                    .emit(Event::Question { context: std::mem::take(&mut context), question })
                    .await;
            },
            answer = answers.next(), if answers_open => match answer {
                Some(answer) => {
                    let line = format!("{answer}\n");
                    if stdin.write_all(line.as_bytes()).await.is_err() {
                        answers_open = false;
                    }
                    let _ = stdin.flush().await;
                }
                None => {
                    answers_open = false;
                    cancelled = true;
                    let _ = child.start_kill();
                }
            },
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| format!("openconnect: {e}"))?;
    if cancelled {
        return Err(String::new());
    }
    if status.success()
        && let Some(secrets) = secrets(&String::from_utf8_lossy(&out))
    {
        return Ok(secrets);
    }
    if !pending.is_empty() {
        push_last(&mut last_lines, String::from_utf8_lossy(&pending).trim());
    }
    Err(last_lines.join("\n"))
}

fn push_last(lines: &mut Vec<String>, line: &str) {
    if line.is_empty() {
        return;
    }
    if lines.len() == ERROR_LINES {
        lines.remove(0);
    }
    lines.push(line.to_owned());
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

    fn lines(text: &str) -> Vec<String> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn args_follow_the_profile() {
        let profile = data(&[
            ("gateway", "vpn.example.org"),
            ("protocol", "gp"),
            ("cacert", "/etc/vpn/ca.pem"),
            ("proxy", ""),
        ]);
        assert_eq!(
            args(&profile, Some("tester")).unwrap(),
            [
                "--authenticate",
                "--quiet",
                "--protocol=gp",
                "--user=tester",
                "--cafile=/etc/vpn/ca.pem",
                "--",
                "vpn.example.org",
            ]
        );
    }

    #[test]
    fn anyconnect_gets_the_browser_and_no_server_gets_nothing() {
        let anyconnect = args(&data(&[("gateway", "vpn.example.org")]), None).unwrap();
        assert!(anyconnect.contains(&"--protocol=anyconnect".to_owned()));
        assert!(anyconnect.contains(&format!("--external-browser={BROWSER}")));
        assert_eq!(
            anyconnect.last().map(String::as_str),
            Some("vpn.example.org")
        );

        let juniper = args(&data(&[("gateway", "vpn"), ("protocol", "juniper")]), None).unwrap();
        assert!(juniper.contains(&"--protocol=nc".to_owned()));

        assert_eq!(args(&data(&[("protocol", "gp")]), Some("tester")), None);
    }

    #[test]
    fn the_certificate_question_carries_host_reason_and_pin() {
        let context = lines(
            "
            Certificate from VPN server \"vpn.example.org\" failed verification.
            Reason: signer not found
            To trust this server in future, perhaps add this to your command line:
                --servercert pin-sha256:AbCd+eF/0123=
            ",
        );
        assert_eq!(
            question(&context, CERTIFICATE_QUESTION),
            Question::Certificate {
                host: "vpn.example.org".to_owned(),
                reason: "signer not found".to_owned(),
                pin: "pin-sha256:AbCd+eF/0123=".to_owned(),
            }
        );
    }

    #[test]
    fn a_list_question_names_its_choices() {
        assert_eq!(
            question(&[], "GROUP: [Staff|Guests|Contractors]:"),
            Question::Choice {
                label: "GROUP:".to_owned(),
                choices: vec!["Staff".into(), "Guests".into(), "Contractors".into()],
            }
        );
    }

    #[test]
    fn only_name_like_captions_show_the_answer() {
        let hidden = |label: &str| match question(&[], label) {
            Question::Text { hidden, .. } => hidden,
            other => panic!("not a text question: {other:?}"),
        };
        assert!(!hidden("Username:"));
        assert!(!hidden("Login group:"));
        assert!(hidden("Password:"));
        assert!(hidden("Passcode for user:"));
        assert!(hidden("Response:"));
        assert!(hidden("Second PIN:"));
    }

    #[test]
    fn secrets_come_from_the_authenticate_lines() {
        let stdout = "COOKIE='3311180634@13561856@1339425499@B315A0E29D16C6FD92EE3B1C'\n\
                      HOST='203.0.113.7'\n\
                      CONNECT_URL='https://vpn.example.org/'\n\
                      FINGERPRINT='pin-sha256:AbCd+eF/0123='\n\
                      RESOLVE='vpn.example.org:203.0.113.7'\n";
        let secrets = secrets(stdout).unwrap();
        assert_eq!(
            secrets["cookie"],
            "3311180634@13561856@1339425499@B315A0E29D16C6FD92EE3B1C"
        );
        assert_eq!(secrets["gateway"], "https://vpn.example.org/");
        assert_eq!(secrets["gwcert"], "pin-sha256:AbCd+eF/0123=");
        assert_eq!(secrets["resolve"], "vpn.example.org:203.0.113.7");
    }

    #[test]
    fn an_empty_resolve_is_left_out_and_a_missing_cookie_fails() {
        let stdout = "COOKIE='abc'\nHOST='vpn'\nCONNECT_URL='https://vpn/'\n\
                      FINGERPRINT='pin-sha256:x='\nRESOLVE=\n";
        assert!(!secrets(stdout).unwrap().contains_key("resolve"));
        assert_eq!(secrets("HOST='vpn'\nFINGERPRINT='pin-sha256:x='\n"), None);
    }
}
