// SPDX-License-Identifier: GPL-3.0-or-later

//! The window that asks for a connection's secrets, installed as wmde-network-secrets.
//!
//! The applet's secret agent cannot open a window of its own: it talks to the panel, not to the
//! compositor. It starts this program with pipes instead and writes one JSON [`Request`] line to
//! its stdin. The window answers with one JSON line of secrets on stdout; closing it without an
//! answer means cancel. The window also goes away when its stdin closes, which is how the applet
//! withdraws it when NetworkManager cancels the request.

use std::{
    borrow::Cow,
    collections::HashMap,
    io::{BufRead, Read, Write},
};

use cosmic::{
    Element, Task,
    app::{ApplicationExt, Chrome, Core, frame_class},
    iced::{
        Length, Subscription,
        keyboard::{self, Key, key::Named},
        window,
    },
    widget::{self, autosize::autosize, button, column, container, secure_input, text},
};
use futures::channel::mpsc::{UnboundedSender, unbounded};
use secure_string::SecureString;
use serde::{Deserialize, Serialize};

use crate::{
    fl,
    openconnect::{self, Question},
    vpn_secrets::SecretKind,
};

const APP_ID: &str = "fun.wmde.NetworkSecrets";
const DIALOG_WIDTH: f32 = 420.0;

/// What the applet asks the window for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    /// The connection name, shown in the title bar.
    pub title: String,
    pub ask: Ask,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Ask {
    /// One field per secret key; `message` is the plugin's own text.
    Fields {
        message: Option<String>,
        fields: Vec<(String, SecretKind)>,
    },
    /// An OpenConnect sign-in; `args` is `None` when the profile names no server.
    OpenConnect {
        uuid: String,
        args: Option<Vec<String>>,
        servercert: Option<String>,
    },
}

/// Runs the window for the request on stdin.
pub fn run() -> cosmic::iced::Result {
    let mut line = String::new();
    let request = match std::io::stdin().lock().read_line(&mut line) {
        Ok(n) if n > 0 => serde_json::from_str::<Request>(&line).map_err(|e| e.to_string()),
        Ok(_) => Err("no request".to_owned()),
        Err(e) => Err(e.to_string()),
    };
    let request = match request {
        Ok(request) => request,
        Err(e) => {
            tracing::error!("wmde-network-secrets: {e}");
            std::process::exit(1);
        }
    };

    std::thread::spawn(|| {
        let mut rest = Vec::new();
        let _ = std::io::stdin().lock().read_to_end(&mut rest);
        std::process::exit(0);
    });

    let settings = cosmic::app::Settings::default()
        .no_main_window(true)
        .exit_on_close(false);
    cosmic::app::run::<SecretsDialog>(settings, request)
}

struct SecretsDialog {
    core: Core,
    window: window::Id,
    title: String,
    state: State,
}

enum State {
    Fields {
        message: Option<String>,
        fields: Vec<Field>,
    },
    OpenConnect {
        uuid: String,
        /// Answers for `openconnect`; closing the channel stops it.
        answers: UnboundedSender<String>,
        /// The server certificate pin the user trusts for this profile.
        servercert: Option<String>,
        step: Step,
    },
}

struct Field {
    key: String,
    kind: SecretKind,
    value: SecureString,
    hidden: bool,
    id: widget::Id,
}

enum Step {
    Working,
    Question {
        context: Vec<String>,
        question: Question,
        answer: SecureString,
        hidden: bool,
    },
    Failed(String),
}

#[derive(Debug, Clone)]
enum Message {
    Input(usize, SecureString),
    ToggleHidden(usize),
    Answer(SecureString),
    ToggleAnswer,
    /// Connects with the fields, sends the answer, or trusts the server certificate.
    Submit,
    Choice(String),
    Cancel,
    Drag,
    OpenConnect(openconnect::Event),
    Done,
}

const ANSWER_ID: &str = "openconnect-answer";

impl cosmic::Application for SecretsDialog {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = Request;
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, request: Request) -> (Self, Task<cosmic::Action<Message>>) {
        let mut settings = window::Settings {
            resizable: false,
            // Paired with `resizable`: the client side drag-resize handler reads only this
            // border.
            resize_border: 0,
            decorations: false,
            transparent: true,
            ..Default::default()
        };
        settings.platform_specific.application_id = APP_ID.to_owned();
        let (window, open) = window::open(settings);

        let mut tasks = Vec::new();
        let mut first_field = None;
        let state = match request.ask {
            Ask::Fields { message, fields } => {
                let fields: Vec<Field> = fields
                    .into_iter()
                    .enumerate()
                    .map(|(index, (key, kind))| Field {
                        key,
                        kind,
                        value: SecureString::from(String::new()),
                        hidden: kind != SecretKind::User,
                        id: widget::Id::new(format!("secret-{index}")),
                    })
                    .collect();
                first_field = fields.first().map(|first| first.id.clone());
                State::Fields { message, fields }
            }
            Ask::OpenConnect {
                uuid,
                args,
                servercert,
            } => {
                let (answers, answers_rx) = unbounded();
                let step = match args {
                    Some(args) => {
                        tasks.push(
                            Task::stream(openconnect::run(args, answers_rx))
                                .map(|event| cosmic::Action::App(Message::OpenConnect(event))),
                        );
                        Step::Working
                    }
                    None => Step::Failed(fl!("openconnect-no-server")),
                };
                State::OpenConnect {
                    uuid,
                    answers,
                    servercert,
                    step,
                }
            }
        };

        // A field cannot take focus before its window exists.
        tasks.push(match first_field {
            Some(id) => open.then(move |_| widget::text_input::focus(id.clone())),
            None => open.discard(),
        });

        let mut app = Self {
            core,
            window,
            title: request.title,
            state,
        };
        tasks.push(app.set_window_title(app.title.clone(), window));
        (app, Task::batch(tasks))
    }

    /// Closing the window from outside, such as with a keyboard shortcut, cancels too.
    fn on_close_requested(&self, _id: window::Id) -> Option<Message> {
        Some(Message::Cancel)
    }

    fn subscription(&self) -> Subscription<Message> {
        keyboard::listen().filter_map(|event| match event {
            keyboard::Event::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            } => Some(Message::Cancel),
            _ => None,
        })
    }

    fn update(&mut self, message: Message) -> Task<cosmic::Action<Message>> {
        match message {
            Message::Input(index, value) => {
                if let State::Fields { fields, .. } = &mut self.state
                    && let Some(field) = fields.get_mut(index)
                {
                    field.value = value;
                }
            }
            Message::ToggleHidden(index) => {
                if let State::Fields { fields, .. } = &mut self.state
                    && let Some(field) = fields.get_mut(index)
                {
                    field.hidden = !field.hidden;
                }
            }
            Message::Answer(value) => {
                if let State::OpenConnect {
                    step: Step::Question { answer, .. },
                    ..
                } = &mut self.state
                {
                    *answer = value;
                }
            }
            Message::ToggleAnswer => {
                if let State::OpenConnect {
                    step: Step::Question { hidden, .. },
                    ..
                } = &mut self.state
                {
                    *hidden = !*hidden;
                }
            }
            Message::Submit => return self.submit(),
            Message::Choice(choice) => {
                if let State::OpenConnect { answers, step, .. } = &mut self.state
                    && matches!(step, Step::Question { .. })
                {
                    let _ = answers.unbounded_send(choice);
                    *step = Step::Working;
                }
            }
            Message::Cancel | Message::Done => {
                if let State::OpenConnect { answers, .. } = &self.state {
                    answers.close_channel();
                }
                return cosmic::iced::exit();
            }
            Message::Drag => return self.core.drag(Some(self.window)),
            Message::OpenConnect(event) => return self.openconnect_event(event),
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        widget::Space::new().into()
    }

    fn view_window(&self, _id: window::Id) -> Element<'_, Message> {
        let spacing = self.core.system_theme().cosmic().spacing;
        let cancel = || button::standard(fl!("cancel")).on_press(Message::Cancel);
        let mut dialog = widget::dialog().width(Length::Fixed(DIALOG_WIDTH));
        let mut controls: Vec<Element<'_, Message>> = Vec::new();

        match &self.state {
            State::Fields { message, fields } => {
                if let Some(message) = message {
                    dialog = dialog.body(message.as_str());
                }
                for (index, field) in fields.iter().enumerate() {
                    controls.push(
                        secure_input(
                            "",
                            Cow::Borrowed(field.value.unsecure()),
                            Some(Message::ToggleHidden(index)),
                            field.hidden,
                        )
                        .id(field.id.clone())
                        .label(field_label(field))
                        .on_input(move |s| Message::Input(index, s.into()))
                        .on_paste(move |s| Message::Input(index, s.into()))
                        .on_submit(|_| Message::Submit)
                        .width(Length::Fill)
                        .into(),
                    );
                }
                dialog = dialog
                    .primary_action(
                        button::suggested(fl!("secrets-connect")).on_press(Message::Submit),
                    )
                    .secondary_action(cancel());
            }
            State::OpenConnect { step, .. } => match step {
                Step::Working => {
                    dialog = dialog
                        .body(fl!("openconnect-signing-in"))
                        .secondary_action(cancel());
                }
                Step::Question {
                    context,
                    question,
                    answer,
                    hidden,
                } => {
                    if !context.is_empty() {
                        dialog = dialog.body(context.join("\n"));
                    }
                    match question {
                        Question::Text { label, .. } => {
                            controls.push(
                                secure_input(
                                    "",
                                    Cow::Borrowed(answer.unsecure()),
                                    Some(Message::ToggleAnswer),
                                    *hidden,
                                )
                                .id(widget::Id::new(ANSWER_ID))
                                .label(label.as_str())
                                .on_input(|s| Message::Answer(s.into()))
                                .on_paste(|s| Message::Answer(s.into()))
                                .on_submit(|_| Message::Submit)
                                .width(Length::Fill)
                                .into(),
                            );
                            dialog = dialog.primary_action(
                                button::suggested(fl!("openconnect-next"))
                                    .on_press(Message::Submit),
                            );
                        }
                        Question::Choice { label, choices } => {
                            controls.push(text::body(label.as_str()).into());
                            for choice in choices {
                                // A text button's width reaches only its label row; the
                                // width that fills has to sit on a custom button.
                                controls.push(
                                    button::custom(
                                        text::body(choice.as_str())
                                            .center()
                                            .width(Length::Fill)
                                            .height(Length::Fill),
                                    )
                                    .class(cosmic::theme::Button::Standard)
                                    .width(Length::Fill)
                                    .height(Length::Fixed(f32::from(spacing.space_l)))
                                    .on_press(Message::Choice(choice.clone()))
                                    .into(),
                                );
                            }
                        }
                        Question::Certificate { host, reason, pin } => {
                            dialog = dialog
                                .body(fl!("openconnect-untrusted", host = host.as_str()))
                                .primary_action(
                                    button::suggested(fl!("openconnect-trust"))
                                        .on_press(Message::Submit),
                                );
                            controls.push(text::body(reason.as_str()).into());
                            controls.push(text::caption(pin.as_str()).into());
                        }
                    }
                    dialog = dialog.secondary_action(cancel());
                }
                Step::Failed(error) => {
                    dialog = dialog.body(fl!("openconnect-failed")).primary_action(
                        button::standard(fl!("openconnect-close")).on_press(Message::Cancel),
                    );
                    controls.push(text::body(error.as_str()).into());
                }
            },
        }

        if !controls.is_empty() {
            dialog = dialog.control(column::with_children(controls).spacing(spacing.space_xs));
        }

        // The window sizes itself to its content, so it cannot take a preset's fixed-size
        // frame. The title bar is pinned to the card's width: left to fill, it would take the
        // whole of autosize's unbounded limits.
        let content = container(column::with_children([
            container(
                Chrome::dialog(self.title.as_str(), Message::Cancel, Message::Drag)
                    .header(&self.core, self.window),
            )
            .width(Length::Fixed(DIALOG_WIDTH))
            .into(),
            Element::from(dialog),
        ]))
        .padding(1)
        .class(frame_class());

        autosize(content, widget::Id::new(APP_ID))
            .min_width(1.)
            .min_height(1.)
            .into()
    }
}

impl SecretsDialog {
    fn submit(&mut self) -> Task<cosmic::Action<Message>> {
        match &mut self.state {
            State::Fields { fields, .. } => {
                // Each key gets its own value; a field left empty is not sent.
                let secrets: HashMap<String, String> = fields
                    .iter()
                    .filter(|field| !field.value.unsecure().is_empty())
                    .map(|field| (field.key.clone(), field.value.unsecure().to_owned()))
                    .collect();
                reply(&secrets)
            }
            State::OpenConnect {
                uuid,
                answers,
                servercert,
                step,
            } => {
                let Step::Question {
                    question, answer, ..
                } = step
                else {
                    return Task::none();
                };
                let mut task = Task::none();
                let reply = match question {
                    Question::Text { .. } => answer.unsecure().to_owned(),
                    Question::Certificate { pin, .. } => {
                        *servercert = Some(pin.clone());
                        task = Task::future(openconnect::remember_servercert(
                            uuid.clone(),
                            pin.clone(),
                        ))
                        .discard();
                        "yes".to_owned()
                    }
                    Question::Choice { .. } => return Task::none(),
                };
                let _ = answers.unbounded_send(reply);
                *step = Step::Working;
                task
            }
        }
    }

    fn openconnect_event(&mut self, event: openconnect::Event) -> Task<cosmic::Action<Message>> {
        let State::OpenConnect {
            answers,
            servercert,
            step,
            ..
        } = &mut self.state
        else {
            return Task::none();
        };

        match event {
            openconnect::Event::Question { context, question } => {
                // A certificate the user trusted before is accepted without asking again.
                if let Question::Certificate { pin, .. } = &question
                    && servercert.as_deref() == Some(pin.as_str())
                {
                    let _ = answers.unbounded_send("yes".to_owned());
                    return Task::none();
                }
                let text_question = matches!(question, Question::Text { .. });
                let hidden = matches!(question, Question::Text { hidden: true, .. });
                *step = Step::Question {
                    context,
                    question,
                    answer: SecureString::from(String::new()),
                    hidden,
                };
                if text_question {
                    return widget::text_input::focus(widget::Id::new(ANSWER_ID));
                }
                Task::none()
            }
            openconnect::Event::Finished(Ok(secrets)) => reply(&secrets),
            openconnect::Event::Finished(Err(error)) if error.is_empty() => cosmic::iced::exit(),
            openconnect::Event::Finished(Err(error)) => {
                tracing::warn!("OpenConnect sign-in failed: {error}");
                *step = Step::Failed(error);
                Task::none()
            }
        }
    }
}

/// Hands the secrets to the applet and closes the window.
fn reply(secrets: &HashMap<String, String>) -> Task<cosmic::Action<Message>> {
    match serde_json::to_string(secrets) {
        Ok(line) => {
            let mut stdout = std::io::stdout().lock();
            if let Err(e) = writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
                tracing::error!("wmde-network-secrets: replying failed: {e}");
            }
        }
        Err(e) => tracing::error!("wmde-network-secrets: replying failed: {e}"),
    }
    cosmic::task::message(cosmic::Action::App(Message::Done))
}

fn field_label(field: &Field) -> String {
    match field.kind {
        SecretKind::User => fl!("secret-user"),
        SecretKind::Password => fl!("vpn-secret-password"),
        SecretKind::PreSharedKey => fl!("vpn-secret-psk"),
        SecretKind::KeyPassword => fl!("vpn-secret-key-password"),
        SecretKind::Pin => fl!("vpn-secret-pin"),
        SecretKind::ProxyPassword => fl!("vpn-secret-proxy-password"),
        SecretKind::Other => field.key.clone(),
    }
}
