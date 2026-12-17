// SPDX-License-Identifier: GPL-3.0-or-later

mod app;
mod config;
mod localize;
mod openconnect;
mod secrets_dialog;
mod vpn_secrets;

use crate::localize::localize;

pub fn run() -> cosmic::iced::Result {
    localize();
    app::run()
}

/// The window that asks for a connection's secrets, started by the applet's secret agent.
pub fn run_secrets_window() -> cosmic::iced::Result {
    localize();
    secrets_dialog::run()
}

/// `openconnect --external-browser` runs this with the single sign-on page of an AnyConnect
/// server as its only argument. Only `https://` pages are opened.
pub fn open_sign_on_page() -> cosmic::iced::Result {
    let url = std::env::args().nth(1).unwrap_or_default();
    if !url.starts_with("https://") {
        tracing::error!("not opening {url:?}: only https pages are opened");
        std::process::exit(1);
    }
    match std::process::Command::new("xdg-open").arg(&url).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            tracing::error!("xdg-open {url}: {status}");
            std::process::exit(1);
        }
        Err(e) => {
            tracing::error!("xdg-open {url}: {e}");
            std::process::exit(1);
        }
    }
}
