// SPDX-License-Identifier: GPL-3.0-only

//! Runs the client against answers in the markup of the web API.

use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;

use super::*;

const SESSION: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response>\
    <SesInfo>SessionID=abc</SesInfo><TokInfo>token-0</TokInfo></response>";
const OK: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response>OK</response>";

struct Sent {
    path: String,
    body: Option<String>,
    token: Option<String>,
    cookie: Option<String>,
}

/// Gives the answers in their order and fails a request to any other path.
#[derive(Default)]
struct Recorded {
    answers: StdMutex<VecDeque<(&'static str, Answer)>>,
    sent: StdMutex<Vec<Sent>>,
}

impl Transport for Recorded {
    async fn send(
        &self,
        path: &str,
        body: Option<String>,
        headers: Vec<(&'static str, String)>,
    ) -> Result<Answer, Error> {
        let header = |name: &str| {
            headers
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        };
        self.sent.lock().unwrap().push(Sent {
            path: path.to_owned(),
            body,
            token: header(TOKEN),
            cookie: header("Cookie"),
        });
        let (expected, answer) = self.answers.lock().unwrap().pop_front().expect(path);
        assert_eq!(path, expected);
        Ok(answer)
    }
}

fn client(answers: &[(&'static str, &str)]) -> Client<Recorded> {
    let recorded = Recorded::default();
    recorded
        .answers
        .lock()
        .unwrap()
        .extend(answers.iter().enumerate().map(|(i, (path, body))| {
            let headers = vec![(TOKEN.to_owned(), format!("token-{}", i + 1))];
            let body = (*body).to_owned();
            (*path, Answer { body, headers })
        }));
    Client::new(recorded)
}

fn sent(client: &Client<Recorded>) -> std::sync::MutexGuard<'_, Vec<Sent>> {
    client.transport.sent.lock().unwrap()
}

fn error_body(code: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><error><code>{code}</code><message></message></error>"
    )
}

const MONITORING: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response>\
    <ConnectionStatus>901</ConnectionStatus><WifiConnectionStatus></WifiConnectionStatus>\
    <SignalStrength></SignalStrength><SignalIcon>3</SignalIcon>\
    <CurrentNetworkType>19</CurrentNetworkType><CurrentServiceDomain>3</CurrentServiceDomain>\
    <RoamingStatus>0</RoamingStatus><SimStatus>1</SimStatus><maxsignal>5</maxsignal></response>";
const PIN_READY: &str = "<response><SimState>257</SimState><PinOptState>258</PinOptState>\
    <SimPinTimes>3</SimPinTimes><SimPukTimes>10</SimPukTimes></response>";
const PLMN: &str = "<response><State>0</State><FullName>Vodafone UA</FullName>\
    <ShortName>Vodafone</ShortName><Numeric>25501</Numeric><Rat>7</Rat></response>";

#[tokio::test]
async fn a_working_stick_shows_its_network() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("monitoring/status", MONITORING),
        ("pin/status", PIN_READY),
        ("net/current-plmn", PLMN),
    ]);
    assert_eq!(
        client.status().await.unwrap(),
        Status {
            operator: Some("Vodafone UA".into()),
            signal: Bars::of(3, 5),
            generation: Some(Generation::G4),
            roaming: false,
            connection: Connection::Connected,
            need: None,
        }
    );
    assert!(
        sent(&client)[1..]
            .iter()
            .all(|sent| sent.cookie.as_deref() == Some("SessionID=abc"))
    );
}

#[tokio::test]
async fn a_locked_card_says_what_it_needs() {
    for (state, need) in [(255, Need::Sim), (260, Need::Pin), (261, Need::Puk)] {
        let pin = format!("<response><SimState>{state}</SimState></response>");
        let client = client(&[
            ("webserver/SesTokInfo", SESSION),
            ("monitoring/status", MONITORING),
            ("pin/status", &pin),
            (
                "net/current-plmn",
                "<response><State>1</State><FullName></FullName></response>",
            ),
        ]);
        let status = client.status().await.unwrap();
        assert_eq!(status.need, Some(need));
        assert_eq!((status.signal, status.operator), (None, None));
    }
}

#[tokio::test]
async fn a_page_closed_with_a_password_is_named() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("monitoring/status", &error_body("100003")),
    ]);
    assert_eq!(client.status().await, Err(Error::Needs(Need::Password)));
}

const LIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response><Count>2</Count><Messages>\
    <Message><Smstat>1</Smstat><Index>40001</Index><Phone>Vodafone</Phone>\
    <Content>Tariff &amp; bonus</Content><Date>2026-12-20 09:15:00</Date><Sca></Sca>\
    <SaveType>4</SaveType><Priority>0</Priority><SmsType>1</SmsType></Message>\
    <Message><Smstat>0</Smstat><Index>40002</Index><Phone>+380501112233</Phone>\
    <Content>\u{41f}\u{440}\u{438}\u{432}\u{456}\u{442}\u{1}\nnew line</Content>\
    <Date>2026-12-22 10:52:01</Date><Sca></Sca><SaveType>4</SaveType><Priority>0</Priority>\
    <SmsType>2</SmsType></Message></Messages></response>";

#[tokio::test]
async fn messages_come_the_newest_first() {
    let client = client(&[("webserver/SesTokInfo", SESSION), ("sms/sms-list", LIST)]);
    let messages = client.messages().await.unwrap();
    assert_eq!(messages[0].id, SmsId("40002".into()));
    assert_eq!(messages[0].from, "+380501112233");
    // A raw control character is dropped, the line break stays.
    assert_eq!(
        messages[0].text,
        "\u{41f}\u{440}\u{438}\u{432}\u{456}\u{442}\nnew line"
    );
    assert_eq!(messages[1].text, "Tariff & bonus");

    let sent = sent(&client);
    let body = sent[1].body.as_deref().unwrap();
    let order = [
        "PageIndex",
        "ReadCount",
        "BoxType",
        "SortType",
        "Ascending",
        "UnreadPreferred",
    ]
    .map(|name| body.find(&format!("<{name}>")).unwrap());
    assert!(order.is_sorted(), "{body}");
}

#[tokio::test]
async fn an_empty_list_is_no_error() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        (
            "sms/sms-list",
            "<response><Count>0</Count><Messages></Messages></response>",
        ),
        (
            "sms/sms-count",
            "<response><LocalUnread>1</LocalUnread><LocalInbox>6</LocalInbox></response>",
        ),
    ]);
    assert_eq!(client.messages().await.unwrap(), []);
    assert_eq!(client.message_count().await.unwrap(), (6, 1));
}

#[tokio::test]
async fn every_post_takes_a_fresh_token() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("sms/delete-sms", OK),
        ("sms/send-sms", OK),
    ]);
    client.delete_sms(&SmsId("40001".into())).await.unwrap();
    client.send_sms("+380501112233", "1 < 2").await.unwrap();
    let sent = sent(&client);
    assert_eq!(sent[1].token.as_deref(), Some("token-0"));
    // The answer to the first request brought this one.
    assert_eq!(sent[2].token.as_deref(), Some("token-2"));
    assert!(
        sent[1]
            .body
            .as_deref()
            .unwrap()
            .contains("<Index>40001</Index>")
    );
    let body = sent[2].body.as_deref().unwrap();
    assert!(body.contains("<Phones><Phone>+380501112233</Phone></Phones>"));
    assert!(body.contains("<Content>1 &lt; 2</Content><Length>5</Length>"));
}

#[tokio::test]
async fn a_forgotten_session_is_opened_again_once() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("sms/delete-sms", &error_body("125002")),
        ("webserver/SesTokInfo", SESSION),
        ("sms/delete-sms", &error_body("125003")),
    ]);
    let result = client.delete_sms(&SmsId("1".into())).await;
    assert_eq!(result, Err(Error::Refused("125003".into())));
    let paths: Vec<_> = sent(&client).iter().map(|sent| sent.path.clone()).collect();
    assert_eq!(paths.len(), 4);
}

#[tokio::test(start_paused = true)]
async fn ussd_waits_for_the_network_and_can_go_on() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("ussd/send", OK),
        ("ussd/get", &error_body(USSD_PENDING)),
        ("ussd/get", &error_body(USSD_PENDING)),
        (
            "ussd/get",
            "<response><content>1. Balance\n2. Tariff</content></response>",
        ),
        ("ussd/status", "<response><result>2</result></response>"),
        ("ussd/send", OK),
        ("ussd/get", "<response><content>120.50</content></response>"),
        ("ussd/status", "<response><result>0</result></response>"),
    ]);
    let menu = client.ussd("*101#").await.unwrap();
    assert_eq!(
        (menu.text.as_str(), menu.more),
        ("1. Balance\n2. Tariff", true)
    );
    let balance = client.ussd("1").await.unwrap();
    assert_eq!((balance.text.as_str(), balance.more), ("120.50", false));
    let sent = sent(&client);
    assert!(
        sent[1]
            .body
            .as_deref()
            .unwrap()
            .contains("<content>*101#</content>")
    );
}

#[tokio::test(start_paused = true)]
async fn ussd_gives_up_on_a_silent_network() {
    let pending = error_body(USSD_PENDING);
    let polls = USSD_TIMEOUT.as_millis().div_ceil(USSD_PERIOD.as_millis()) as usize;
    let mut answers = vec![("webserver/SesTokInfo", SESSION), ("ussd/send", OK)];
    answers.extend(std::iter::repeat_n(("ussd/get", pending.as_str()), polls));
    answers.push(("ussd/release", OK));
    assert_eq!(client(&answers).ussd("*101#").await, Err(Error::NoReply));
}

#[tokio::test]
async fn a_page_that_is_no_stick_is_refused() {
    for body in [
        "<html><body>router</body></html>",
        "not found",
        "",
        "<response></response>",
    ] {
        let client = client(&[("webserver/SesTokInfo", body)]);
        assert_eq!(
            client.open_session().await,
            Err(Error::Unsupported),
            "{body}"
        );
    }
}

#[test]
fn tokens_are_found_in_every_form() {
    let header = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(
        next_tokens(&[header("__RequestVerificationToken", "a")]),
        ["a"]
    );
    assert_eq!(next_tokens(&[header(TOKEN, "a#b#c#")]), ["a", "b", "c"]);
    assert_eq!(
        next_tokens(&[
            header("__RequestVerificationTokenone", "a"),
            header("__RequestVerificationTokentwo", "b"),
            header(TOKEN, "x"),
        ]),
        ["a", "b"]
    );
    assert!(next_tokens(&[]).is_empty());
}
