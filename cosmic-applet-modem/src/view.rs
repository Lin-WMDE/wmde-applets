// SPDX-License-Identifier: GPL-3.0-only

//! The popup.

use cosmic::{
    Element,
    applet::{menu_button, padded_control},
    iced::{
        Alignment, Border, Color, Length,
        advanced::text::{Ellipsize, EllipsizeHeightLimit, Wrapping},
    },
    theme,
    widget::{
        Column, Id, button, checkbox, column, divider, icon, indeterminate_circular, row,
        scrollable, secure_input, selectable_text, text,
        text_editor::{self, text_editor},
        text_input, toggler,
    },
};
use wmde_modem::{Need, Sms};

use crate::{
    app::{Ask, Device, Draft, Message, Open, PIN_INPUT, Report, TEXT_INPUT, TO_INPUT, USSD_INPUT},
    fl, words,
};

/// About five messages; the rest is scrolled to.
const LIST_HEIGHT: f32 = 260.0;
const REPLY_HEIGHT: f32 = 160.0;
const EDITOR_HEIGHT: f32 = 120.0;
/// Between a field, its button and what is said about them.
const GAP: u16 = 8;

impl Device {
    pub fn view(&self) -> Element<'_, Message> {
        let mut content = column::with_capacity(12).push(self.header());
        content = match (&self.draft, self.status.need) {
            (_, Some(need)) => content.push(self.need(need)),
            (Some(draft), None) => content.push(line()).push(draft.view()),
            (None, None) => content
                .push(self.internet())
                .push(line())
                .push(self.ussd())
                .push(line())
                .push(self.messages()),
        };
        content
            .push(line())
            .push(menu_button(text::body(fl!("settings"))).on_press(Message::OpenSettings))
            .padding([GAP, 0])
            .into()
    }

    fn header(&self) -> Element<'_, Message> {
        let mut words = column::with_capacity(2).push(text::heading(words::title(&self.status)));
        if self.status.need.is_none() {
            words = words.push(text::body(words::state(&self.status)));
        }
        padded_control(
            row::with_capacity(2)
                .push(icon::from_name(self.icon()).size(24).symbolic(true))
                .push(words)
                .align_y(Alignment::Center)
                .spacing(12),
        )
        .into()
    }

    /// The modem does not work yet, and what is to be done about it.
    fn need(&self, need: Need) -> Element<'_, Message> {
        let content = column::with_capacity(4).spacing(GAP);
        let page = |hint| {
            let open = button::standard(fl!("open-page")).on_press(Message::OpenPage);
            let hint = column::with_capacity(2).spacing(GAP).push(text::body(hint));
            hint.push_maybe(self.modem.page().map(|_| open))
        };
        let content = match need {
            Need::Sim => content.push(text::body(fl!("need-sim-hint"))),
            Need::Puk => content.push(text::body(fl!("need-puk-hint"))),
            Need::Password => content.push(page(fl!("need-password-hint"))),
            Need::Pin { .. } if !self.status.can.pin => {
                content.push(page(fl!("need-pin-page-hint")))
            }
            Need::Pin { attempts } => {
                let input = secure_input(fl!("pin"), self.pin.input.unsecure(), None, true)
                    .id(Id::new(PIN_INPUT))
                    .on_input(|pin| ask(Ask::PinInput(pin.into())))
                    .on_submit(|_| ask(Ask::EnterPin));
                let ready = self.pin.is_whole() && !self.pin.running;
                let enter = button::suggested(fl!("unlock"))
                    .on_press_maybe(ready.then_some(ask(Ask::EnterPin)));
                content
                    .push(field(input, enter))
                    .push_maybe(self.pin.error.as_ref().map(failure))
                    .push_maybe(
                        attempts.map(|count| text::body(fl!("pin-attempts", count = count))),
                    )
            }
        };
        padded_control(content).into()
    }

    fn internet(&self) -> Element<'_, Message> {
        let data = self.data();
        let switch = toggler(data.is_some_and(|data| data.on))
            .label(fl!("internet"))
            .on_toggle_maybe(data.map(|_| |on| ask(Ask::Internet(on))))
            .text_size(12)
            .width(Length::Fill);
        let mut content = column::with_capacity(4).spacing(GAP).push(switch);
        if let Some(data) = data {
            content = content.push(
                checkbox(data.roaming || self.internet.warning)
                    .label(fl!("internet-roaming"))
                    .text_size(12)
                    .on_toggle(|on| ask(Ask::Roaming(on))),
            );
        }
        if self.internet.warning {
            content = content.push(question(
                fl!("roaming-warning"),
                fl!("allow"),
                Ask::AllowRoaming,
                Ask::KeepRoamingOff,
            ));
        }
        padded_control(content.push_maybe(self.internet.error.as_ref().map(failure))).into()
    }

    fn ussd(&self) -> Element<'_, Message> {
        let ussd = &self.ussd;
        let heading = text::heading(fl!("ussd"));
        let mut content = column::with_capacity(4).spacing(GAP).push(heading);
        let can = self.status.can.ussd;
        let hint = if ussd.waits() {
            fl!("ussd-choice")
        } else {
            "*101#".to_owned()
        };
        let mut input = text_input(hint, &ussd.input).id(Id::new(USSD_INPUT));
        if can {
            input = input
                .on_input(|text| ask(Ask::UssdInput(text)))
                .on_submit(|_| ask(Ask::SendUssd));
        }
        let ready = can && !ussd.running && !ussd.input.trim().is_empty();
        let send =
            button::standard(fl!("send")).on_press_maybe(ready.then_some(ask(Ask::SendUssd)));
        content = content.push(field(input, send));
        if !can {
            content = content.push(text::body(fl!("ussd-unsupported")));
        } else if ussd.running {
            content = content.push(waiting(fl!("ussd-waiting")));
        }
        content = match &ussd.reply {
            Some(Ok(reply)) => {
                let text = selectable_text(reply.text.as_str())
                    .size(12)
                    .wrapping(Wrapping::WordOrGlyph)
                    .width(Length::Fill);
                let end = button::standard(fl!("ussd-end")).on_press(ask(Ask::EndUssd));
                content
                    .push(limited(text, REPLY_HEIGHT))
                    .push_maybe(reply.more.then_some(end))
            }
            Some(Err(err)) => content.push(failure(err)),
            None => content,
        };
        padded_control(content).into()
    }

    fn messages(&self) -> Element<'_, Message> {
        let can = self.status.can.sms;
        let write = button::standard(fl!("sms-write"))
            .on_press_maybe(can.then_some(ask(Ask::WriteSms(String::new()))));
        let mut head = column::with_capacity(2).spacing(GAP).push(
            row::with_capacity(2)
                .push(text::heading(fl!("sms")).width(Length::Fill))
                .push(write)
                .align_y(Alignment::Center),
        );
        head = match &self.report {
            Some(Report::Sent(to)) => head.push(text::body(fl!("sms-sent", to = to.as_str()))),
            Some(Report::Failed(err)) => head.push(failure(err)),
            None => head,
        };
        if !can {
            head = head.push(text::body(fl!("sms-unsupported")));
        } else if self.messages.is_empty() {
            head = head.push(text::body(fl!("sms-none")));
        }
        let today = jiff::Zoned::now().date();
        let list = self.messages.iter().fold(Column::new(), |list, sms| {
            let when = sms.time.map(|time| words::when(time, today));
            let open = self.open.as_ref().filter(|open| open.id == sms.id);
            list.push(message(sms, when.unwrap_or_default(), open))
        });
        column::with_capacity(2)
            .push(padded_control(head))
            .push(limited(list, LIST_HEIGHT))
            .into()
    }
}

impl Draft {
    fn view(&self) -> Element<'_, Message> {
        let to = text_input(fl!("sms-to"), &self.to)
            .id(Id::new(TO_INPUT))
            .on_input(|to| ask(Ask::ToInput(to)));
        let editor = text_editor(&self.text)
            .id(Id::new(TEXT_INPUT))
            .placeholder(fl!("sms-text"))
            .font(cosmic::font::default())
            .size(12)
            .height(Length::Fixed(EDITOR_HEIGHT))
            .padding(8)
            .style(editor_style)
            .on_action(|action| ask(Ask::TextInput(action)));
        let written = self.text.text();
        let count = fl!("sms-parts", count = words::parts(written.trim_end()));
        let send =
            button::suggested(fl!("send")).on_press_maybe(self.whole().map(|_| ask(Ask::SendSms)));
        let drop = button::standard(fl!("cancel"))
            .on_press_maybe((!self.sending).then_some(ask(Ask::DropDraft)));
        let content = column::with_capacity(6)
            .spacing(GAP)
            .push(text::heading(fl!("sms-new")))
            .push(to)
            .push(editor)
            .push_maybe(self.error.as_ref().map(|err| alarm(words::send_error(err))))
            .push_maybe(self.sending.then(|| waiting(fl!("sms-sending"))))
            .push(
                row::with_capacity(3)
                    .push(text::body(count).width(Length::Fill))
                    .push(drop)
                    .push(send)
                    .align_y(Alignment::Center)
                    .spacing(GAP),
            );
        padded_control(content).into()
    }
}

fn message<'a>(sms: &'a Sms, when: String, open: Option<&Open>) -> Element<'a, Message> {
    let one_line = Ellipsize::End(EllipsizeHeightLimit::Lines(1));
    let head = row::with_capacity(2)
        .push(
            text::heading(sms.from.as_str())
                .ellipsize(one_line)
                .width(Length::Fill),
        )
        .push(text::body(when))
        .spacing(GAP);
    let pressed = ask(Ask::OpenSms(sms.id.clone()));
    let Some(open) = open else {
        // One line of it, wherever the message itself starts a new one.
        let start = sms.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let start = text::body(start).ellipsize(one_line).width(Length::Fill);
        return menu_button(column::with_capacity(2).push(head).push(start))
            .on_press(pressed)
            .into();
    };
    let whole = selectable_text(sms.text.as_str())
        .size(12)
        .wrapping(Wrapping::WordOrGlyph)
        .width(Length::Fill);
    let actions: Element<'_, Message> = if open.deleting {
        question(
            fl!("sms-delete-question"),
            fl!("delete"),
            Ask::DeleteSms(sms.id.clone()),
            Ask::DeletingSms(false),
        )
    } else {
        // There is no answering a name.
        let reply = words::number(&sms.from)
            .map(|to| button::standard(fl!("sms-reply")).on_press(ask(Ask::WriteSms(to))));
        row::with_capacity(3)
            .push_maybe(reply)
            .push(button::standard(fl!("copy")).on_press(ask(Ask::CopySms(sms.id.clone()))))
            .push(button::standard(fl!("delete")).on_press(ask(Ask::DeletingSms(true))))
            .spacing(GAP)
            .into()
    };
    column::with_capacity(2)
        .push(menu_button(head).on_press(pressed))
        .push(padded_control(
            column::with_capacity(2)
                .spacing(GAP)
                .push(whole)
                .push(actions),
        ))
        .into()
}

fn ask(ask: Ask) -> Message {
    Message::Ask(ask)
}

fn line<'a>() -> Element<'a, Message> {
    let spacing = theme::spacing();
    padded_control(divider::horizontal::default())
        .padding([spacing.space_xxs, spacing.space_s])
        .into()
}

fn field<'a>(
    input: impl Into<Element<'a, Message>>,
    button: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    row::with_capacity(2)
        .push(input)
        .push(button)
        .align_y(Alignment::Center)
        .spacing(GAP)
        .into()
}

/// Something that is not to be done by accident.
fn question<'a>(words: String, yes: String, action: Ask, back: Ask) -> Element<'a, Message> {
    let buttons = row::with_capacity(2)
        .push(button::standard(yes).on_press(ask(action)))
        .push(button::standard(fl!("cancel")).on_press(ask(back)))
        .spacing(GAP);
    column::with_capacity(2)
        .spacing(GAP)
        .push(text::body(words))
        .push(buttons)
        .into()
}

fn waiting<'a>(words: String) -> Element<'a, Message> {
    row::with_capacity(2)
        .push(indeterminate_circular().size(16.0))
        .push(text::body(words))
        .align_y(Alignment::Center)
        .spacing(GAP)
        .into()
}

fn failure<'a>(error: &wmde_modem::Error) -> Element<'a, Message> {
    alarm(words::error(error))
}

fn alarm<'a>(words: String) -> Element<'a, Message> {
    let color = theme::active().cosmic().destructive_text_color();
    text::body(words)
        .class(theme::Text::Color(color.into()))
        .into()
}

fn limited<'a>(content: impl Into<Element<'a, Message>>, height: f32) -> Element<'a, Message> {
    cosmic::widget::container(scrollable(content))
        .max_height(height)
        .into()
}

/// The look of the text fields next to it; its own has twice their border.
fn editor_style(theme: &theme::Theme, status: text_editor::Status) -> text_editor::Style {
    let cosmic = theme.cosmic();
    let container = theme.current_container();
    let border = match status {
        text_editor::Status::Focused { .. } => cosmic.accent.base,
        _ => container.component.divider,
    };
    text_editor::Style {
        background: Color {
            a: 0.25,
            ..container.small_widget.into()
        }
        .into(),
        border: Border {
            radius: cosmic.corner_radii.radius_s.into(),
            width: 2.0,
            color: border.into(),
        },
        placeholder: Color {
            a: 0.7,
            ..container.on.into()
        },
        value: container.on.into(),
        selection: cosmic.accent_color().into(),
    }
}
