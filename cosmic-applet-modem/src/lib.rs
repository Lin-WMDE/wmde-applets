// SPDX-License-Identifier: GPL-3.0-only

//! A mobile modem on the panel: signal, internet, messages and USSD.
//!
//! What is written and read here is private. Message texts, numbers, USSD replies and the PIN
//! code never go to the log.

mod app;
mod localize;
mod notify;
mod view;
mod words;

pub fn run() -> cosmic::iced::Result {
    localize::localize();
    app::run()
}
