// SPDX-License-Identifier: GPL-3.0-only

use std::process::Command;

use cosmic::{
    Element, Task, app,
    applet::token::subscription::{TokenRequest, TokenUpdate, activation_token_subscription},
    cctk::sctk::reexports::calloop,
    iced::{
        self, Subscription,
        platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup},
        stream,
        widget::row,
        window,
    },
    surface,
    widget::{Id, text_editor, text_input},
};
use futures::{SinkExt, channel::mpsc};
use secure_string::SecureString;
use wmde_modem::{Bars, Data, Error, Event, Modem, Sms, SmsId, Status, UssdReply};

use crate::{notify, words};

pub const APP_ID: &str = "fun.wmde.AppletModem";
pub const PIN_INPUT: &str = "pin";
pub const TO_INPUT: &str = "to";
pub const TEXT_INPUT: &str = "text";
pub const USSD_INPUT: &str = "ussd";
const SETTINGS: &str = "wmde-settings network";
/// No SIM card has a longer one.
const PIN_LENGTH: usize = 8;

pub fn run() -> iced::Result {
    cosmic::applet::run::<App>(())
}

#[derive(Default)]
struct App {
    core: app::Core,
    popup: Option<window::Id>,
    token_tx: Option<calloop::channel::Sender<TokenRequest>>,
    device: Option<Device>,
    /// The message that was being written when the modem went. A modem may be back in a moment.
    left: Option<Draft>,
    /// Counts the modems, so that an answer of one that is gone is not taken for the next.
    count: u64,
}

/// The attached modem with all that is on the screen about it.
pub struct Device {
    pub modem: Modem,
    pub status: Status,
    pub messages: Vec<Sms>,
    pub internet: Internet,
    pub pin: Pin,
    pub ussd: Ussd,
    /// The message being written.
    pub draft: Option<Draft>,
    /// The one of the messages shown in full.
    pub open: Option<Open>,
    /// What came of the last thing done with the messages.
    pub report: Option<Report>,
}

#[derive(Default)]
pub struct Internet {
    /// Asked for and not in the status yet.
    pub wanted: Option<Data>,
    pub error: Option<Error>,
    /// Roaming is to be allowed once the user has read what it may cost.
    pub warning: bool,
}

pub struct Pin {
    pub input: SecureString,
    pub running: bool,
    pub error: Option<Error>,
}

impl Default for Pin {
    fn default() -> Self {
        Self {
            input: SecureString::from(""),
            running: false,
            error: None,
        }
    }
}

#[derive(Default)]
pub struct Ussd {
    pub input: String,
    pub running: bool,
    pub reply: Option<Result<UssdReply, Error>>,
}

impl Ussd {
    /// The network waits for a choice.
    pub fn waits(&self) -> bool {
        matches!(&self.reply, Some(Ok(reply)) if reply.more)
    }
}

#[derive(Default)]
pub struct Draft {
    pub to: String,
    pub text: text_editor::Content<cosmic::Renderer>,
    pub sending: bool,
    pub error: Option<Error>,
}

pub struct Open {
    pub id: SmsId,
    /// Asked whether to delete it.
    pub deleting: bool,
}

pub enum Report {
    Sent(String),
    Failed(Error),
}

impl Device {
    fn new(modem: Modem) -> Self {
        Self {
            modem,
            status: Status::default(),
            messages: Vec::new(),
            internet: Internet::default(),
            pin: Pin::default(),
            ussd: Ussd::default(),
            draft: None,
            open: None,
            report: None,
        }
    }

    pub fn data(&self) -> Option<Data> {
        self.internet.wanted.or(self.status.data)
    }

    pub fn icon(&self) -> &'static str {
        if self.status.need.is_some() {
            return "network-cellular-no-route-symbolic";
        }
        match self.status.signal.map(Bars::get) {
            None => "network-cellular-offline-symbolic",
            Some(0) => "network-cellular-signal-none-symbolic",
            Some(1) => "network-cellular-signal-weak-symbolic",
            Some(2) => "network-cellular-signal-ok-symbolic",
            Some(3) => "network-cellular-signal-good-symbolic",
            Some(_) => "network-cellular-signal-excellent-symbolic",
        }
    }

    /// What is only half done is not shown the next time the popup opens. A message being
    /// written and a USSD dialogue stay.
    fn popup_closed(&mut self) {
        self.internet.warning = false;
        self.internet.error = None;
        self.pin = Pin {
            running: self.pin.running,
            ..Pin::default()
        };
        self.open = None;
        self.report = None;
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    CloseRequested(window::Id),
    Opened(window::Id),
    Modem(Event),
    /// An answer to something the modem was asked for, with the count of the modem.
    Answer(u64, Answer),
    Ask(Ask),
    Notified,
    OpenSettings,
    OpenPage,
    Token(TokenUpdate),
    Surface(surface::Action<Message>),
}

/// What the user does in the popup.
#[derive(Debug, Clone)]
pub enum Ask {
    Internet(bool),
    /// Allows it only after the warning.
    Roaming(bool),
    AllowRoaming,
    KeepRoamingOff,
    PinInput(SecureString),
    EnterPin,
    UssdInput(String),
    SendUssd,
    EndUssd,
    OpenSms(SmsId),
    CopySms(SmsId),
    /// Before the message is gone for good.
    DeletingSms(bool),
    DeleteSms(SmsId),
    /// To this number, or to one still to be entered.
    WriteSms(String),
    ToInput(String),
    TextInput(text_editor::Action),
    SendSms,
    DropDraft,
}

#[derive(Debug, Clone)]
pub enum Answer {
    Internet(Data, Result<(), Error>),
    Pin(Result<(), Error>),
    Ussd(Result<UssdReply, Error>),
    UssdEnded,
    Sent(String, Result<(), Error>),
    Deleted(Result<(), Error>),
}

impl Answer {
    /// The window has no names of errors, they are for the log.
    fn log_failure(&self) {
        let (action, error) = match self {
            Self::Internet(_, Err(err)) => ("switching the internet", err),
            Self::Pin(Err(err)) => ("entering the PIN code", err),
            Self::Ussd(Err(err)) => ("a USSD request", err),
            Self::Sent(_, Err(err)) => ("sending a message", err),
            Self::Deleted(Err(err)) => ("deleting a message", err),
            _ => return,
        };
        tracing::warn!("{action} failed: {error}");
    }
}

impl App {
    fn toggle_popup(&mut self) -> app::Task<Message> {
        if let Some(popup) = self.popup.take() {
            if let Some(device) = &mut self.device {
                device.popup_closed();
            }
            return destroy_popup(popup);
        }
        let Some(parent) = self.core.main_window_id() else {
            return Task::none();
        };
        let id = window::Id::unique();
        self.popup = Some(id);
        let settings = self
            .core
            .applet
            .get_popup_settings(parent, id, None, None, None);
        get_popup(settings)
    }

    /// To where something is to be typed first.
    fn focus(&self) -> app::Task<Message> {
        let Some(device) = &self.device else {
            return Task::none();
        };
        match &device.draft {
            _ if device.status.need.is_some() => text_input::focus(Id::new(PIN_INPUT)),
            Some(draft) if draft.to.is_empty() => text_input::focus(Id::new(TO_INPUT)),
            Some(_) => iced::widget::operation::focus(Id::new(TEXT_INPUT)),
            None => Task::none(),
        }
    }

    fn event(&mut self, event: Event) -> app::Task<Message> {
        match (event, &mut self.device) {
            (Event::Added(modem), _) => {
                self.count += 1;
                let mut device = Device::new(modem);
                device.draft = self.left.take();
                self.device = Some(device);
            }
            (Event::Removed, _) => {
                self.left = self.device.take().and_then(|device| device.draft);
                if let Some(draft) = &mut self.left {
                    draft.sending = false;
                }
                if let Some(popup) = self.popup.take() {
                    return destroy_popup(popup);
                }
            }
            (Event::Status(status), Some(device)) => device.status = status,
            (Event::Messages(messages), Some(device)) => {
                let open = device.open.as_ref();
                if open.is_some_and(|open| messages.iter().all(|sms| sms.id != open.id)) {
                    device.open = None;
                }
                device.messages = messages;
            }
            (Event::NewSms(sms), Some(_)) => {
                return perform(async {
                    if let Err(err) = notify::message(sms).await {
                        tracing::error!("no notification about a message: {err}");
                    }
                    Message::Notified
                });
            }
            (_, None) => {}
        }
        Task::none()
    }

    fn ask(&mut self, ask: Ask) -> app::Task<Message> {
        let count = self.count;
        let Some(device) = &mut self.device else {
            return Task::none();
        };
        let modem = device.modem.clone();
        match ask {
            Ask::Internet(on) => {
                if let Some(data) = device.data() {
                    return device.set_internet(count, Data { on, ..data });
                }
            }
            Ask::Roaming(true) => device.internet.warning = true,
            Ask::KeepRoamingOff => device.internet.warning = false,
            Ask::Roaming(false) | Ask::AllowRoaming => {
                device.internet.warning = false;
                let roaming = matches!(ask, Ask::AllowRoaming);
                if let Some(data) = device.data() {
                    return device.set_internet(count, Data { roaming, ..data });
                }
            }
            Ask::PinInput(pin) => {
                let digits = pin.unsecure().chars().all(|c| c.is_ascii_digit());
                if digits && pin.unsecure().len() <= PIN_LENGTH {
                    device.pin.input = pin;
                }
            }
            Ask::EnterPin => {
                if device.pin.running || !device.pin.is_whole() {
                    return Task::none();
                }
                let pin = std::mem::take(&mut device.pin).input;
                device.pin.running = true;
                return perform(async move {
                    let result = modem.enter_pin(pin.unsecure()).await;
                    Message::Answer(count, Answer::Pin(result))
                });
            }
            Ask::UssdInput(input) => device.ussd.input = input,
            Ask::SendUssd => {
                let text = device.ussd.input.trim().to_owned();
                if device.ussd.running || text.is_empty() {
                    return Task::none();
                }
                device.ussd.running = true;
                device.ussd.reply = None;
                return perform(async move {
                    let result = modem.ussd(&text).await;
                    Message::Answer(count, Answer::Ussd(result))
                });
            }
            Ask::EndUssd => {
                device.ussd = Ussd {
                    running: true,
                    ..Ussd::default()
                };
                return perform(async move {
                    if let Err(err) = modem.cancel_ussd().await {
                        // The network ends it by itself after a while.
                        tracing::warn!("the USSD dialogue was not ended: {err}");
                    }
                    Message::Answer(count, Answer::UssdEnded)
                });
            }
            Ask::OpenSms(id) => {
                let same = device.open.as_ref().is_some_and(|open| open.id == id);
                device.open = (!same).then_some(Open {
                    id,
                    deleting: false,
                });
            }
            Ask::CopySms(id) => {
                if let Some(sms) = device.messages.iter().find(|sms| sms.id == id) {
                    return iced::clipboard::write(sms.text.clone());
                }
            }
            Ask::DeletingSms(deleting) => {
                if let Some(open) = &mut device.open {
                    open.deleting = deleting;
                }
            }
            Ask::DeleteSms(id) => {
                device.open = None;
                device.report = None;
                return perform(async move {
                    Message::Answer(count, Answer::Deleted(modem.delete_sms(&id).await))
                });
            }
            Ask::WriteSms(to) => {
                device.report = None;
                device.draft = Some(Draft {
                    to,
                    ..Draft::default()
                });
                return self.focus();
            }
            Ask::ToInput(to) => {
                if let Some(draft) = &mut device.draft {
                    draft.to = to;
                }
            }
            Ask::TextInput(action) => {
                if let Some(draft) = &mut device.draft {
                    draft.text.perform(action);
                }
            }
            Ask::SendSms => {
                let Some(draft) = &mut device.draft else {
                    return Task::none();
                };
                let Some((to, text)) = draft.whole() else {
                    return Task::none();
                };
                draft.sending = true;
                draft.error = None;
                return perform(async move {
                    let result = modem.send_sms(&to, &text).await;
                    Message::Answer(count, Answer::Sent(to, result))
                });
            }
            Ask::DropDraft => device.draft = None,
        }
        Task::none()
    }

    fn answer(&mut self, answer: Answer) -> app::Task<Message> {
        answer.log_failure();
        let Some(device) = &mut self.device else {
            return Task::none();
        };
        match answer {
            Answer::Internet(data, result) => {
                device.internet.wanted = None;
                match result {
                    // The status follows, but not at once.
                    Ok(()) => device.status.data = Some(data),
                    Err(err) => device.internet.error = Some(err),
                }
            }
            Answer::Pin(result) => {
                device.pin = Pin {
                    error: result.err(),
                    ..Pin::default()
                };
                return self.focus();
            }
            Answer::Ussd(result) => {
                device.ussd.running = false;
                if result.is_ok() {
                    device.ussd.input.clear();
                }
                device.ussd.reply = Some(result);
                if device.ussd.waits() {
                    return text_input::focus(Id::new(USSD_INPUT));
                }
            }
            Answer::UssdEnded => device.ussd.running = false,
            Answer::Sent(to, Ok(())) => {
                device.draft = None;
                device.report = Some(Report::Sent(to));
            }
            Answer::Sent(_, Err(err)) => {
                if let Some(draft) = &mut device.draft {
                    draft.sending = false;
                    draft.error = Some(err);
                }
            }
            Answer::Deleted(result) => device.report = result.err().map(Report::Failed),
        }
        Task::none()
    }

    /// Starts a program with the focus passed on to its window.
    fn start(&self, exec: String) {
        if let Some(tx) = &self.token_tx {
            let app_id = APP_ID.to_owned();
            let _ = tx.send(TokenRequest { app_id, exec });
        }
    }
}

impl Device {
    fn set_internet(&mut self, count: u64, data: Data) -> app::Task<Message> {
        if self.internet.wanted.is_some() {
            return Task::none();
        }
        let before = self.status.data;
        self.internet.wanted = Some(data);
        self.internet.error = None;
        let modem = self.modem.clone();
        perform(async move {
            let result = if before.is_some_and(|before| before.on != data.on) {
                modem.set_data(data.on).await
            } else {
                modem.set_roaming(data.roaming).await
            };
            Message::Answer(count, Answer::Internet(data, result))
        })
    }
}

impl Pin {
    /// Long enough for a try, which is not to be wasted.
    pub fn is_whole(&self) -> bool {
        self.input.unsecure().len() >= 4
    }
}

impl Draft {
    /// The number and the text, once both are there.
    pub fn whole(&self) -> Option<(String, String)> {
        let text = self.text.text().trim_end().to_owned();
        let ready = !self.sending && !text.is_empty();
        ready.then(|| words::number(&self.to))?.map(|to| (to, text))
    }
}

fn perform(answer: impl Future<Output = Message> + Send + 'static) -> app::Task<Message> {
    cosmic::task::future(async { cosmic::Action::App(answer.await) })
}

/// Watches for a modem for as long as the applet runs.
fn modems() -> Subscription<Message> {
    Subscription::run(|| {
        stream::channel(16, |mut output: mpsc::Sender<Message>| async move {
            let (events, mut received) = tokio::sync::mpsc::channel(16);
            let forward = async {
                while let Some(event) = received.recv().await {
                    let _ = output.send(Message::Modem(event)).await;
                }
            };
            futures::join!(wmde_modem::watch(events), forward);
            tracing::error!("the modems are not watched any more");
        })
    })
}

impl cosmic::Application for App {
    type Message = Message;
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    const APP_ID: &'static str = APP_ID;

    fn init(core: app::Core, _flags: ()) -> (Self, app::Task<Message>) {
        let app = Self {
            core,
            ..Self::default()
        };
        let queue = perform(async {
            if let Err(err) = notify::is_ours().await {
                tracing::error!("no session bus for notifications: {err}");
            }
            Message::Notified
        });
        (app, queue)
    }

    fn core(&self) -> &app::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut app::Core {
        &mut self.core
    }

    fn on_close_requested(&self, id: window::Id) -> Option<Message> {
        Some(Message::CloseRequested(id))
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            modems(),
            window::open_events().map(Message::Opened),
            activation_token_subscription(0).map(Message::Token),
        ])
    }

    fn update(&mut self, message: Message) -> app::Task<Message> {
        match message {
            Message::TogglePopup => return self.toggle_popup(),
            Message::CloseRequested(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                    if let Some(device) = &mut self.device {
                        device.popup_closed();
                    }
                }
            }
            // A field cannot take the focus before its window is there.
            Message::Opened(id) if self.popup == Some(id) => return self.focus(),
            Message::Opened(_) => {}
            Message::Modem(event) => return self.event(event),
            Message::Ask(ask) => return self.ask(ask),
            Message::Answer(count, answer) if count == self.count => return self.answer(answer),
            Message::Answer(..) | Message::Notified => {}
            Message::OpenSettings => self.start(SETTINGS.to_owned()),
            Message::OpenPage => {
                if let Some(page) = self.device.as_ref().and_then(|device| device.modem.page()) {
                    self.start(format!("xdg-open {page}"));
                }
            }
            Message::Token(TokenUpdate::Init(tx)) => self.token_tx = Some(tx),
            Message::Token(TokenUpdate::Finished) => self.token_tx = None,
            Message::Token(TokenUpdate::ActivationToken { token, exec }) => {
                let mut words = exec.split(' ');
                let mut command = Command::new(words.next().unwrap_or_default());
                command.args(words);
                if let Some(token) = token {
                    command.env("XDG_ACTIVATION_TOKEN", &token);
                    command.env("DESKTOP_STARTUP_ID", &token);
                }
                tokio::spawn(cosmic_launch::process::spawn(command));
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let applet = &self.core.applet;
        // Without a modem the window shrinks to nothing, and the panel leaves no place for it.
        let content: Element<'_, Message> = match &self.device {
            Some(device) => applet
                .applet_tooltip(
                    applet
                        .icon_button(device.icon())
                        .on_press_down(Message::TogglePopup),
                    words::tooltip(&device.status),
                    self.popup.is_some(),
                    Message::Surface,
                    None,
                )
                .into(),
            None => row(Vec::<Element<'_, Message>>::new()).into(),
        };

        // In the overflow popup the bounds come configured and the window must not resize.
        let configured = applet
            .suggested_bounds
            .as_ref()
            .is_some_and(|bounds| bounds.width > 0. && bounds.height > 0.);
        if configured {
            content
        } else {
            applet.autosize_window(content).into()
        }
    }

    fn view_window(&self, _id: window::Id) -> Element<'_, Message> {
        let content = self.device.as_ref().map(Device::view);
        self.core
            .applet
            .popup_container(content.unwrap_or_else(|| row(Vec::new()).into()))
            .into()
    }

    fn style(&self) -> Option<iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}
