// SPDX-License-Identifier: GPL-3.0-only

//! The web API of Huawei HiLink sticks and their clones, XML over plain HTTP.
//!
//! Every request carries the session cookie, every `POST` a token as well. Tokens are good for
//! one request; the answer brings the next one in a header. A stick that has forgotten the
//! session answers with an error 12500x, and the request is made once more in a new session.
//!
//! The elements of a request go in the order of the web page: some firmware reads them by
//! position.

use std::fmt;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{Mutex, Notify, OnceCell};
use tokio::time::{Instant, sleep};

use crate::{
    Abilities, Bars, Connection, Data, Error, Generation, Need, Sms, SmsId, Status, Time,
    UssdReply, sort_messages,
};

const TIMEOUT: Duration = Duration::from_secs(10);
/// How long the network may think about a USSD request, and how often the stick is asked.
const USSD_TIMEOUT: Duration = Duration::from_secs(40);
const USSD_PERIOD: Duration = Duration::from_millis(700);
/// One page of messages, the most the stick gives at once.
const PAGE: u32 = 20;

const TOKEN: &str = "__requestverificationtoken";
const COOKIE: &str = "SessionID=";

/// What a request comes back with. Header names are lower case.
#[derive(Clone, Default)]
pub(crate) struct Answer {
    pub(crate) body: String,
    pub(crate) headers: Vec<(String, String)>,
}

/// Carries requests to the stick; the tests put recorded answers here.
pub(crate) trait Transport {
    fn send(
        &self,
        path: &str,
        body: Option<String>,
        headers: Vec<(&'static str, String)>,
    ) -> impl Future<Output = Result<Answer, Error>> + Send;
}

pub(crate) struct Http {
    client: reqwest::Client,
    base: String,
}

impl Http {
    pub(crate) fn new(card: &str, address: Ipv4Addr) -> Result<Self, Error> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            // The stick is on the local link: no proxy, and no following it anywhere else.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            // With the card down the address would be looked for through the other routes.
            .interface(card)
            .build()
            .map_err(|_| Error::Unreachable)?;
        Ok(Self {
            client,
            base: format!("http://{address}/api/"),
        })
    }
}

impl Transport for Http {
    async fn send(
        &self,
        path: &str,
        body: Option<String>,
        headers: Vec<(&'static str, String)>,
    ) -> Result<Answer, Error> {
        let url = format!("{}{path}", self.base);
        let mut request = match body {
            Some(body) => self
                .client
                .post(url)
                .header(
                    "Content-Type",
                    "application/x-www-form-urlencoded; charset=UTF-8",
                )
                .body(body),
            None => self.client.get(url),
        };
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let answer = request.send().await.map_err(|_| Error::Unreachable)?;
        if !answer.status().is_success() {
            return Err(Error::Unsupported);
        }
        let headers = answer
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
            .collect();
        let body = answer.text().await.map_err(|_| Error::Unreachable)?;
        Ok(Answer { body, headers })
    }
}

/// Handles the requests; shared by the watcher and whoever asks for something.
#[derive(Clone)]
pub(crate) struct Modem {
    client: Arc<Client<Http>>,
    address: Ipv4Addr,
}

impl fmt::Debug for Modem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HiLink")
    }
}

impl std::ops::Deref for Modem {
    type Target = Client<Http>;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl Modem {
    pub(crate) fn page(&self) -> String {
        format!("http://{}/", self.address)
    }

    /// The stick behind the network card, if there is one: anything else does not answer the
    /// first request the way a stick does.
    pub(crate) async fn find(card: &str, address: Ipv4Addr) -> Option<Self> {
        let client = Client::new(Http::new(card, address).ok()?);
        client.open_session().await.ok()?;
        Some(Self {
            client: Arc::new(client),
            address,
        })
    }
}

pub(crate) struct Client<T> {
    transport: T,
    session: Mutex<Session>,
    /// Set in the firmware, so asked for once.
    abilities: OnceCell<Abilities>,
    /// Something was changed on request: worth a look before the next round.
    pub(crate) changed: Notify,
}

#[derive(Default)]
struct Session {
    cookie: Option<String>,
    tokens: Vec<String>,
}

impl<T: Transport> Client<T> {
    fn new(transport: T) -> Self {
        Self {
            transport,
            session: Mutex::default(),
            abilities: OnceCell::new(),
            changed: Notify::new(),
        }
    }

    async fn open_session(&self) -> Result<(), Error> {
        let mut session = self.session.lock().await;
        self.renew(&mut session).await
    }

    async fn renew(&self, session: &mut Session) -> Result<(), Error> {
        let answer = self
            .transport
            .send("webserver/SesTokInfo", None, Vec::new())
            .await?;
        let fields = Fields::parse(&answer.body)?;
        let cookie = fields.text("SesInfo").ok_or(Error::Unsupported)?;
        let token = fields.text("TokInfo").ok_or(Error::Unsupported)?;
        // Some firmware gives the whole cookie, some its value only.
        let cookie = match cookie.starts_with(COOKIE) {
            true => cookie,
            false => format!("{COOKIE}{cookie}"),
        };
        *session = Session {
            cookie: Some(cookie),
            tokens: vec![token],
        };
        Ok(())
    }

    async fn get(&self, path: &str) -> Result<Fields, Error> {
        self.request(path, None).await
    }

    async fn post(&self, path: &str, body: String) -> Result<Fields, Error> {
        self.request(path, Some(body)).await
    }

    async fn request(&self, path: &str, body: Option<String>) -> Result<Fields, Error> {
        // Held for the whole request: a token is good once, and two requests at a time would
        // spoil the session for each other.
        let mut session = self.session.lock().await;
        if session.cookie.is_none() || (body.is_some() && session.tokens.is_empty()) {
            self.renew(&mut session).await?;
        }
        match self.request_once(&mut session, path, body.clone()).await {
            Err(Error::Refused(code)) if is_session_error(&code) => {
                self.renew(&mut session).await?;
                self.request_once(&mut session, path, body).await
            }
            result => result,
        }
    }

    async fn request_once(
        &self,
        session: &mut Session,
        path: &str,
        body: Option<String>,
    ) -> Result<Fields, Error> {
        let mut headers = Vec::new();
        if let Some(cookie) = &session.cookie {
            headers.push(("Cookie", cookie.clone()));
        }
        if body.is_some() && !session.tokens.is_empty() {
            headers.push((TOKEN, session.tokens.remove(0)));
        }
        let answer = self.transport.send(path, body, headers).await?;
        session.tokens.extend(next_tokens(&answer.headers));
        Fields::parse(&answer.body)
    }

    pub(crate) async fn status(&self) -> Result<Status, Error> {
        // Everything but a stick that is gone or closed is best effort: what one page does not
        // tell, another one may, and the rest stays unknown.
        let monitoring = match self.get("monitoring/status").await {
            Ok(monitoring) => Some(monitoring),
            Err(err @ (Error::Unreachable | Error::Needs(_))) => return Err(err),
            Err(_) => None,
        };
        let pin = self.get("pin/status").await.unwrap_or_default();
        let plmn = self.get("net/current-plmn").await.unwrap_or_default();
        let mut status = status(
            monitoring.as_ref().unwrap_or(&Fields::default()),
            &pin,
            &plmn,
        );
        if monitoring.is_none() {
            let device = self.get("device/information").await.unwrap_or_default();
            if device.text("WanIPAddress").is_some() {
                status.connection = Connection::Connected;
            }
        }
        if status.signal.is_none() && status.need.is_none() {
            let signal = self.get("device/signal").await.unwrap_or_default();
            status.signal = measured(&signal);
        }
        status.data = self.data().await;
        status.can = self.abilities().await;
        Ok(status)
    }

    async fn data(&self) -> Option<Data> {
        let switch = self.get("dialup/mobile-dataswitch").await.ok()?;
        let dialup = self.get("dialup/connection").await.unwrap_or_default();
        Some(Data {
            on: switch.number("dataswitch")? == 1,
            roaming: dialup.number(ROAMING) == Some(1),
        })
    }

    pub(crate) async fn set_data(&self, on: bool) -> Result<(), Error> {
        let on = if on { "1" } else { "0" };
        self.change("dialup/mobile-dataswitch", xml(&[("dataswitch", on)]))
            .await
    }

    pub(crate) async fn set_roaming(&self, allowed: bool) -> Result<(), Error> {
        // The page is written as a whole, so everything else goes back as it was.
        let dialup = self.get("dialup/connection").await?;
        if dialup.number(ROAMING).is_none() {
            return Err(Error::Unsupported);
        }
        let allowed = if allowed { "1" } else { "0" };
        let fields: Vec<_> = dialup
            .texts
            .iter()
            .map(|(name, text)| match name.as_str() {
                ROAMING => (ROAMING, allowed),
                name => (name, text.as_str()),
            })
            .collect();
        self.change("dialup/connection", xml(&fields)).await
    }

    async fn change(&self, path: &str, body: String) -> Result<(), Error> {
        self.post(path, body).await?;
        self.changed.notify_one();
        Ok(())
    }

    async fn abilities(&self) -> Abilities {
        let asked = self.abilities.get_or_try_init(|| async {
            let switches = self.get("global/module-switch").await?;
            // A firmware that does not name one says nothing against it.
            let on = |name| switches.number(name) != Some(0);
            Ok::<_, Error>(Abilities {
                sms: on("sms_enabled"),
                ussd: on("ussd_enabled"),
                pin: false,
            })
        });
        asked.await.copied().unwrap_or(Abilities {
            sms: true,
            ussd: true,
            pin: false,
        })
    }

    /// The modem and its SIM card by their numbers. Some firmware tells them only after a login.
    pub(crate) async fn owner(&self) -> Option<String> {
        let device = self.get("device/information").await.ok()?;
        Some(format!(
            "{} {}",
            device.text("Imei")?,
            device.text("Iccid")?
        ))
    }

    /// The received messages, the newest first.
    pub(crate) async fn messages(&self) -> Result<Vec<Sms>, Error> {
        let answer = self
            .post(
                "sms/sms-list",
                xml(&[
                    ("PageIndex", "1"),
                    ("ReadCount", &PAGE.to_string()),
                    ("BoxType", "1"),
                    ("SortType", "0"),
                    ("Ascending", "0"),
                    ("UnreadPreferred", "0"),
                ]),
            )
            .await?;
        let mut messages = answer.messages;
        sort_messages(&mut messages);
        Ok(messages)
    }

    /// How many messages the stick holds and how many of them are unread. A change means the
    /// list is worth reading again; this request is much lighter.
    pub(crate) async fn message_count(&self) -> Result<(u32, u32), Error> {
        let count = self.get("sms/sms-count").await?;
        Ok((
            count.number("LocalInbox").ok_or(Error::Unsupported)?,
            count.number("LocalUnread").unwrap_or_default(),
        ))
    }

    pub(crate) async fn delete_sms(&self, id: &SmsId) -> Result<(), Error> {
        self.change("sms/delete-sms", xml(&[("Index", &id.0)]))
            .await
    }

    pub(crate) async fn send_sms(&self, to: &str, text: &str) -> Result<(), Error> {
        // The phone sits one level deeper than the other elements. The mode is for the stick to
        // choose the alphabet by; 7 bit letters are plain ASCII here.
        let mode = if text.is_ascii() { "1" } else { "0" };
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let date = Time::from_unix(now.as_secs());
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><request><Index>-1</Index>\
             <Phones><Phone>{}</Phone></Phones><Sca></Sca><Content>{}</Content>\
             <Length>{}</Length><Reserved>{mode}</Reserved><Date>{date}</Date></request>",
            escape(to),
            escape(text),
            text.chars().count(),
        );
        self.post("sms/send-sms", body).await.map(drop)
    }

    pub(crate) async fn ussd(&self, text: &str) -> Result<UssdReply, Error> {
        self.post(
            "ussd/send",
            xml(&[("content", text), ("codeType", "CodeType"), ("timeout", "")]),
        )
        .await?;

        let deadline = Instant::now() + USSD_TIMEOUT;
        loop {
            sleep(USSD_PERIOD).await;
            match self.get("ussd/get").await {
                Ok(answer) => {
                    let text = answer.text("content").unwrap_or_default();
                    let more = self
                        .get("ussd/status")
                        .await
                        .is_ok_and(|status| status.number("result") == Some(USSD_WAITING));
                    return Ok(UssdReply { text, more });
                }
                // The answer is not there yet.
                Err(Error::Refused(code)) if code == USSD_PENDING => {
                    if Instant::now() >= deadline {
                        let _ = self.cancel_ussd().await;
                        return Err(Error::NoReply);
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    pub(crate) async fn cancel_ussd(&self) -> Result<(), Error> {
        self.get("ussd/release").await.map(drop)
    }
}

/// Whether the stick goes online in a foreign network, in `dialup/connection`.
const ROAMING: &str = "RoamAutoConnectEnable";
/// `ussd/get` before the network has answered.
const USSD_PENDING: &str = "111019";
/// `ussd/status` while the network waits for an answer of the user.
const USSD_WAITING: u32 = 2;

/// The fields of an answer. Every answer is flat, except for the list of messages.
#[derive(Default)]
struct Fields {
    texts: Vec<(String, String)>,
    messages: Vec<Sms>,
}

impl Fields {
    fn parse(body: &str) -> Result<Self, Error> {
        // Some firmware puts raw control characters of a message into the XML.
        let body: String = body
            .trim_start_matches('\u{feff}')
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            .collect();
        let document = roxmltree::Document::parse(body.trim()).map_err(|_| Error::Unsupported)?;
        let root = document.root_element();
        match root.tag_name().name() {
            "error" => {
                let code = child_text(root, "code").unwrap_or_default();
                Err(error(&code))
            }
            "response" => Ok(Self {
                texts: root
                    .children()
                    .filter(|node| node.is_element())
                    .map(|node| {
                        let text = node.text().unwrap_or_default().trim().to_owned();
                        (node.tag_name().name().to_owned(), text)
                    })
                    .collect(),
                messages: root
                    .descendants()
                    .filter(|node| node.has_tag_name("Message"))
                    .filter_map(message)
                    .collect(),
            }),
            _ => Err(Error::Unsupported),
        }
    }

    /// Nothing for an element that is empty or not there.
    fn text(&self, name: &str) -> Option<String> {
        self.texts
            .iter()
            .find(|(key, text)| key == name && !text.is_empty())
            .map(|(_, text)| text.clone())
    }

    fn number(&self, name: &str) -> Option<u32> {
        self.text(name)?.parse().ok()
    }
}

fn child_text(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    node.children()
        .find(|child| child.has_tag_name(name))
        .and_then(|child| child.text())
        .map(str::to_owned)
}

fn message(node: roxmltree::Node<'_, '_>) -> Option<Sms> {
    Some(Sms {
        id: SmsId(child_text(node, "Index")?),
        from: child_text(node, "Phone").unwrap_or_default(),
        text: child_text(node, "Content").unwrap_or_default(),
        time: child_text(node, "Date").and_then(|date| Time::parse(&date)),
    })
}

fn status(monitoring: &Fields, pin: &Fields, plmn: &Fields) -> Status {
    let need = match pin.number("SimState") {
        Some(255 | 256) => Some(Need::Sim),
        Some(260) => Some(Need::Pin {
            attempts: pin.number("SimPinTimes"),
        }),
        Some(261) => Some(Need::Puk),
        Some(_) => None,
        // Without the PIN page: 0 is a card that is not there or not usable.
        None => (monitoring.number("SimStatus") == Some(0)).then_some(Need::Sim),
    };
    let signal = monitoring.number("SignalIcon").and_then(|icon| {
        let full = monitoring.number("maxsignal").filter(|full| *full > 0);
        Bars::of(icon, full.unwrap_or(5))
    });
    Status {
        operator: plmn.text("FullName").or_else(|| plmn.text("ShortName")),
        signal: signal.filter(|_| need.is_none()),
        generation: plmn.number("Rat").and_then(generation),
        roaming: monitoring.number("RoamingStatus") == Some(1),
        connection: match monitoring.number("ConnectionStatus") {
            Some(901) => Connection::Connected,
            Some(900) => Connection::Connecting,
            _ => Connection::Offline,
        },
        need,
        data: None,
        can: Abilities::default(),
    }
}

/// The bars for a measured signal, by the thresholds Android draws its own: the reference
/// signal of LTE, the whole received power in older networks.
fn measured(signal: &Fields) -> Option<Bars> {
    // `-103dBm`: the unit is a part of the value, and `>=` or a fraction may be as well.
    let dbm = |name: &str| {
        let text = signal.text(name)?;
        let number = text.trim_start_matches(['>', '<', '=']);
        let number = number.trim_end_matches(|c: char| c.is_alphabetic());
        number.parse::<f32>().ok()
    };
    let (value, steps) = match signal.number("mode") {
        Some(7) => (dbm("rsrp")?, [-128.0, -118.0, -108.0, -98.0]),
        _ => (dbm("rssi")?, [-107.0, -103.0, -97.0, -89.0]),
    };
    let bars = steps.iter().filter(|step| value >= **step).count();
    Bars::of(bars as u32, u32::from(Bars::MAX))
}

/// The access technology numbers of 3GPP TS 27.007, `+COPS`.
fn generation(rat: u32) -> Option<Generation> {
    match rat {
        0 | 1 | 3 => Some(Generation::G2),
        2 | 4..=6 => Some(Generation::G3),
        7 | 9 | 10 => Some(Generation::G4),
        11..=13 => Some(Generation::G5),
        _ => None,
    }
}

fn is_session_error(code: &str) -> bool {
    matches!(code, "125001" | "125002" | "125003")
}

fn error(code: &str) -> Error {
    match code {
        "100002" => Error::Unsupported,
        "100003" => Error::Needs(Need::Password),
        "100004" | "113018" => Error::Busy,
        "111020" => Error::NoReply,
        "111022" => Error::Unsupported,
        code => Error::Refused(code.to_owned()),
    }
}

/// The tokens for the next requests. Newer firmware sends two after a login, some sends a list
/// in one header.
fn next_tokens(headers: &[(String, String)]) -> Vec<String> {
    let find = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    if let Some(one) = find("__requestverificationtokenone") {
        return [Some(one), find("__requestverificationtokentwo")]
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect();
    }
    find(TOKEN)
        .unwrap_or_default()
        .split('#')
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn xml(elements: &[(&str, &str)]) -> String {
    let mut body = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><request>");
    for (name, value) in elements {
        body.push_str(&format!("<{name}>{}</{name}>", escape(value)));
    }
    body.push_str("</request>");
    body
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests;
