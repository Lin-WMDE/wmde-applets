// SPDX-License-Identifier: GPL-3.0-only

//! What the applet says about the modem.

use jiff::civil::Date;
use wmde_modem::{Connection, Error, Generation, Need, Status, Time};

use crate::fl;

pub fn generation(generation: Generation) -> &'static str {
    match generation {
        Generation::G2 => "2G",
        Generation::G3 => "3G",
        Generation::G4 => "4G",
        Generation::G5 => "5G",
    }
}

/// The operator, or what stands in its place.
pub fn title(status: &Status) -> String {
    match (&status.operator, status.need) {
        (_, Some(need)) => self::need(need),
        (Some(operator), None) => operator.clone(),
        (None, None) => fl!("no-network"),
    }
}

/// The line under the operator.
pub fn state(status: &Status) -> String {
    let connection = match (status.connection, status.data) {
        (Connection::Connected, _) => fl!("connected"),
        (Connection::Connecting, _) => fl!("connecting"),
        (Connection::Offline, Some(data)) if !data.on => fl!("internet-off"),
        (Connection::Offline, Some(data)) if status.roaming && !data.roaming => {
            fl!("internet-off-roaming")
        }
        (Connection::Offline, _) => fl!("not-connected"),
    };
    let roaming = status.roaming.then(|| fl!("roaming"));
    status
        .generation
        .map(|now| generation(now).to_owned())
        .into_iter()
        .chain(roaming)
        .chain([connection])
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn tooltip(status: &Status) -> String {
    let title = title(status);
    match status.generation {
        Some(now) if status.need.is_none() => format!("{title}, {}", generation(now)),
        _ => title,
    }
}

pub fn need(need: Need) -> String {
    match need {
        Need::Sim => fl!("need-sim"),
        Need::Pin { .. } => fl!("need-pin"),
        Need::Puk => fl!("need-puk"),
        Need::Password => fl!("need-password"),
    }
}

pub fn error(error: &Error) -> String {
    match error {
        Error::Unreachable => fl!("error-unreachable"),
        Error::Needs(need) => self::need(*need),
        Error::Busy => fl!("error-busy"),
        Error::Unsupported => fl!("error-unsupported"),
        Error::NoReply => fl!("error-no-reply"),
        Error::Denied => fl!("error-denied"),
        Error::WrongPin => fl!("error-wrong-pin"),
        Error::Refused(code) => fl!("error-refused", code = code.as_str()),
    }
}

/// When a message was sent, as short as it can be told.
pub fn when(time: Time, today: Date) -> String {
    let clock = format!("{:02}:{:02}", time.hour, time.minute);
    let date = Date::new(time.year as i16, time.month as i8, time.day as i8).ok();
    if date == Some(today) {
        return fl!("today", time = clock);
    }
    if date.is_some() && date == today.yesterday().ok() {
        return fl!("yesterday", time = clock);
    }
    fl!(
        "date",
        year = time.year.to_string(),
        month = format!("{:02}", time.month),
        day = format!("{:02}", time.day),
        time = clock
    )
}

/// How many messages the text is sent, and paid for, as.
pub fn parts(text: &str) -> usize {
    const BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?\
        ¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";
    const EXTENDED: &str = "\u{c}^{}\\[~]|€";
    let septets = text.chars().try_fold(0, |sum, c| {
        if BASIC.contains(c) {
            Some(sum + 1)
        } else {
            EXTENDED.contains(c).then_some(sum + 2)
        }
    });
    // One message, or one of several, which spend some room on their order.
    let (length, single, several) = match septets {
        Some(septets) => (septets, 160, 153),
        None => (text.encode_utf16().count(), 70, 67),
    };
    if length <= single {
        1
    } else {
        length.div_ceil(several)
    }
}

/// The number as it is dialled, or nothing if it cannot be one.
pub fn number(text: &str) -> Option<String> {
    let number: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '(' | ')'))
        .collect();
    let digits = number.strip_prefix('+').unwrap_or(&number);
    let valid = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    valid.then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_follow_the_alphabet() {
        assert_eq!(parts(""), 1);
        assert_eq!(parts(&"a".repeat(160)), 1);
        assert_eq!(parts(&"a".repeat(161)), 2);
        assert_eq!(parts(&"a".repeat(307)), 3);
        assert_eq!(parts(&"€".repeat(80)), 1);
        assert_eq!(parts(&"€".repeat(81)), 2);
        assert_eq!(parts(&"ї".repeat(70)), 1);
        assert_eq!(parts(&"ї".repeat(71)), 2);
        assert_eq!(parts(&"ї".repeat(135)), 3);
    }

    #[test]
    fn a_number_is_digits() {
        assert_eq!(
            number("+38 (050) 111-22-33").as_deref(),
            Some("+380501112233")
        );
        assert_eq!(number("1000").as_deref(), Some("1000"));
        assert_eq!(number("Vodafone"), None);
        assert_eq!(number("+"), None);
        assert_eq!(number(""), None);
        assert_eq!(number("1+2"), None);
    }

    #[test]
    fn recent_days_have_names() {
        let time = |month, day| Time {
            year: 2027,
            month,
            day,
            hour: 8,
            minute: 5,
            second: 0,
        };
        let today = Date::new(2027, 3, 1).unwrap();
        // The marks around arguments are not a part of what is seen.
        let when = |time| super::when(time, today).replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(when(time(3, 1)), "Today 08:05");
        assert_eq!(when(time(2, 28)), "Yesterday 08:05");
        assert_eq!(when(time(2, 27)), "2027-02-27 08:05");
        assert_eq!(when(time(2, 31)), "2027-02-31 08:05");
    }
}
