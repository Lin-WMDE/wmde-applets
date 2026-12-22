// SPDX-License-Identifier: GPL-3.0-only

//! Runs the client against answers of the web API. The ones marked so were recorded on a live
//! ZOWEE E3372-325, with every name, number and text made up.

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
const DIALUP: &str = "<response><RoamAutoConnectEnable>0</RoamAutoConnectEnable>\
    <MaxIdelTime>600</MaxIdelTime><ConnectMode>0</ConnectMode><MTU>1500</MTU>\
    <auto_dial_switch>1</auto_dial_switch><pdp_always_on>0</pdp_always_on></response>";
const PLMN: &str = "<response><State>0</State><FullName>Vodafone UA</FullName>\
    <ShortName>Vodafone</ShortName><Numeric>25501</Numeric><Rat>7</Rat></response>";

#[tokio::test]
async fn a_working_stick_shows_its_network() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("monitoring/status", MONITORING),
        ("pin/status", PIN_READY),
        ("net/current-plmn", PLMN),
        (
            "dialup/mobile-dataswitch",
            "<response><dataswitch>1</dataswitch></response>",
        ),
        ("dialup/connection", DIALUP),
        (
            "global/module-switch",
            "<response><sms_enabled>1</sms_enabled></response>",
        ),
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
            data: Some(Data {
                on: true,
                roaming: false,
            }),
            can: Abilities {
                sms: true,
                ussd: true,
                pin: false,
            },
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
    for (state, need) in [
        (255, Need::Sim),
        (260, Need::Pin { attempts: Some(2) }),
        (261, Need::Puk),
    ] {
        let pin = format!(
            "<response><SimState>{state}</SimState><SimPinTimes>2</SimPinTimes></response>"
        );
        let client = client(&[
            ("webserver/SesTokInfo", SESSION),
            ("monitoring/status", MONITORING),
            ("pin/status", &pin),
            (
                "net/current-plmn",
                "<response><State>1</State><FullName></FullName></response>",
            ),
            ("dialup/mobile-dataswitch", &error_body("100002")),
            ("global/module-switch", LIVE_SWITCHES),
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

/// Recorded: the value of the cookie without its name.
const LIVE_SESSION: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response>\
    <TokInfo>AbCdEfGhIjKlMnOpQrStUvWxYz012345</TokInfo><SesInfo>Zz0001</SesInfo></response>";
/// Recorded.
const LIVE_SWITCHES: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response>\
    <ussd_enabled>0</ussd_enabled><ussdmenuswitch_enabled>0</ussdmenuswitch_enabled>\
    <bbou_enabled>1</bbou_enabled><sms_enabled>1</sms_enabled><sdcard_enabled>0</sdcard_enabled>\
    </response>";
/// Recorded: the units are a part of the values.
const LIVE_SIGNAL: &str = "<response><rsrq>-18.5dB</rsrq><rsrp>-103dBm</rsrp>\
    <rssi>-65dBm</rssi><sinr>-7dB</sinr><mode>7</mode><band>3</band></response>";
/// Recorded.
const LIVE_PLMN: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<response>\n<State>0</State>\n\
    <FullName>Vodafone UA</FullName>\n<ShortName>Vodafone UA</ShortName>\n\
    <Numeric>25501</Numeric>\n<Rat>7</Rat>\n<Spn></Spn>\n</response>";
/// Recorded, cut to the elements of interest.
const LIVE_DEVICE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<response>\n\
    <DeviceName>E3372-325</DeviceName>\n<Msisdn></Msisdn>\n\
    <SoftwareVersion>3.0.3.61&#40;H057SP15C983&#41;</SoftwareVersion>\n\
    <WanIPAddress>10.0.0.17</WanIPAddress>\n</response>";
/// Recorded: tabs, an empty line and character entities.
const LIVE_LIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<response>
<Count>2</Count>
<Messages>

		<Message>
			<Smstat>0</Smstat>
			<Index>40000</Index>
			<Phone>1000</Phone>
			<Content>Тестове повідомлення &#40;APN&#41;: internet.</Content>
			<Date>2026-01-01 18:49:46</Date>
			<Sca></Sca>
			<SaveType>0</SaveType>
			<Priority>0</Priority>
			<SmsType>2</SmsType>
		</Message>
		<Message>
			<Smstat>0</Smstat>
			<Index>40002</Index>
			<Phone>Operator</Phone>
			<Content>Нагадування: сайт example.com&#x2F;pay</Content>
			<Date>2026-01-01 08:09:49</Date>
			<Sca></Sca>
			<SaveType>0</SaveType>
			<Priority>0</Priority>
			<SmsType>2</SmsType>
		</Message>
	</Messages>
</response>"#;

#[tokio::test]
async fn a_stick_is_told_by_its_numbers() {
    let numbers = "<response><Imei>350000000000000</Imei><Iccid>8938001</Iccid></response>";
    for (page, owner) in [
        (numbers, Some("350000000000000 8938001")),
        (LIVE_DEVICE, None),
    ] {
        let client = client(&[
            ("webserver/SesTokInfo", LIVE_SESSION),
            ("device/information", page),
        ]);
        assert_eq!(client.owner().await.as_deref(), owner);
    }
}

/// The live stick refused this page without a session. Here it stays closed with one as well,
/// and the state comes from the other pages.
#[tokio::test]
async fn the_live_stick_is_read_without_its_status_page() {
    let client = client(&[
        ("webserver/SesTokInfo", LIVE_SESSION),
        ("monitoring/status", &error_body("100005")),
        ("pin/status", &error_body("100002")),
        ("net/current-plmn", LIVE_PLMN),
        ("device/information", LIVE_DEVICE),
        ("device/signal", LIVE_SIGNAL),
        ("dialup/mobile-dataswitch", &error_body("100002")),
        ("global/module-switch", LIVE_SWITCHES),
        ("sms/sms-list", LIVE_LIST),
    ]);
    assert_eq!(
        client.status().await.unwrap(),
        Status {
            operator: Some("Vodafone UA".into()),
            signal: Bars::of(3, 4),
            generation: Some(Generation::G4),
            roaming: false,
            connection: Connection::Connected,
            need: None,
            data: None,
            can: Abilities {
                sms: true,
                ussd: false,
                pin: false,
            },
        }
    );
    let messages = client.messages().await.unwrap();
    assert_eq!(messages[0].text, "Тестове повідомлення (APN): internet.");
    assert_eq!(messages[1].text, "Нагадування: сайт example.com/pay");
    assert_eq!(messages[1].from, "Operator");
    let sent = sent(&client);
    assert!(
        sent[1..]
            .iter()
            .all(|sent| sent.cookie.as_deref() == Some("SessionID=Zz0001"))
    );
    assert_eq!(
        sent.last().unwrap().token.as_deref(),
        Some("AbCdEfGhIjKlMnOpQrStUvWxYz012345")
    );
}

/// Recorded: `ussd/get` on a firmware without USSD.
#[tokio::test(start_paused = true)]
async fn a_firmware_without_ussd_says_so() {
    let body = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<error>\n<code>100002</code>\n<message/>\n</error>";
    let client = client(&[
        ("webserver/SesTokInfo", LIVE_SESSION),
        ("ussd/send", OK),
        ("ussd/get", body),
    ]);
    assert_eq!(client.ussd("*101#").await, Err(Error::Unsupported));
}

#[test]
fn a_measured_signal_becomes_bars() {
    let bars = |mode: u32, name: &str, value: &str| {
        let value = value.replace('>', "&gt;");
        let body = format!("<response><mode>{mode}</mode><{name}>{value}</{name}></response>");
        measured(&Fields::parse(&body).unwrap()).map(Bars::get)
    };
    assert_eq!(bars(7, "rsrp", "-90dBm"), Some(4));
    assert_eq!(bars(7, "rsrp", "-103dBm"), Some(3));
    assert_eq!(bars(7, "rsrp", "-125dBm"), Some(1));
    assert_eq!(bars(7, "rsrp", "-140dBm"), Some(0));
    assert_eq!(bars(2, "rssi", ">=-51dBm"), Some(4));
    assert_eq!(bars(2, "rssi", "-104"), Some(1));
    assert_eq!(bars(7, "rsrp", ""), None);
    assert_eq!(bars(2, "rsrp", "-90dBm"), None);
}

#[tokio::test]
async fn the_internet_is_switched_without_touching_the_rest() {
    let client = client(&[
        ("webserver/SesTokInfo", SESSION),
        ("dialup/mobile-dataswitch", OK),
        ("dialup/connection", DIALUP),
        ("dialup/connection", OK),
    ]);
    client.set_data(false).await.unwrap();
    client.set_roaming(true).await.unwrap();
    let sent = sent(&client);
    let body = |i: usize| sent[i].body.as_deref().unwrap();
    assert!(body(1).ends_with("<request><dataswitch>0</dataswitch></request>"));
    let written = DIALUP
        .replace("response>", "request>")
        .replace("Enable>0<", "Enable>1<");
    assert!(body(3).ends_with(&written), "{}", body(3));
}
