modem = Modem
settings = Network settings...
send = Send
cancel = Cancel
allow = Allow
copy = Copy
delete = Delete

## Status

no-network = No network
# Told in one line after the kind of network; the first one gets a capital letter.
connected = connected
connecting = connecting...
not-connected = not connected
internet-off = internet is off
roaming = roaming

## What the modem needs

need-sim = No SIM card
need-sim-hint = Insert a SIM card into the modem.
need-pin = SIM card is locked
need-pin-page-hint = This modem takes the PIN code on its own page only.
need-puk = SIM card is locked with a PUK code
need-puk-hint = The PIN code was wrong too many times. Get the PUK code from your operator and enter it in a phone with this SIM card.
need-password = Modem page has a password
need-password-hint = The modem shows nothing without its password. Turn the password off on the page of the modem.
open-page = Open the modem page
pin = PIN code
unlock = Unlock
pin-attempts = { $count ->
    [1] The last attempt before the card wants a PUK code.
    *[other] Attempts left: { $count }.
}

## Internet

internet = Mobile internet
internet-roaming = Internet in roaming
roaming-warning = The operator may charge extra for internet in roaming.

## USSD

ussd = USSD request
ussd-choice = Your choice
ussd-end = End
ussd-waiting = Waiting for the network...
ussd-unsupported = This modem has no USSD.

## Messages

sms = Messages
sms-write = Write
sms-new = New message
sms-to = Phone number
sms-text = Text
sms-parts = { $count } SMS
sms-sending = Sending...
sms-sent = Sent to { $to }
sms-none = No messages.
sms-unsupported = This modem has no messages.
sms-reply = Reply
sms-delete-question = Delete this message for good?
sms-from = Message from { $from }
today = Today { $time }
yesterday = Yesterday { $time }
date = { $year }-{ $month }-{ $day } { $time }

## Errors

error-unreachable = The modem does not answer.
error-busy = The modem is busy with another request.
error-unsupported = This modem cannot do that.
error-no-reply = The network did not answer.
error-denied = You are not allowed to do that.
error-wrong-pin = Wrong PIN code.
error-refused = The modem or the network refused.
error-refused-code = The modem or the network refused, code { $code }.
error-send-refused = The network did not accept the message. Check the balance and whether this number may send SMS.
