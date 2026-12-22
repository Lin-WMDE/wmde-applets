modem = Модем
settings = Налаштування мережі...
send = Надіслати
cancel = Скасувати
allow = Увімкнути
copy = Копіювати
delete = Видалити

## Status

no-network = Немає мережі
# Told in one line after the kind of network; the first one gets a capital letter.
connected = підключено
connecting = підключення...
not-connected = не підключено
internet-off = інтернет вимкнено
roaming = роумінг

## What the modem needs

need-sim = Немає SIM-картки
need-sim-hint = Вставте SIM-картку в модем.
need-pin = SIM-картку заблоковано
need-pin-page-hint = Цей модем приймає PIN-код лише на власній сторінці.
need-puk = SIM-картку заблоковано PUK-кодом
need-puk-hint = PIN-код забагато разів ввели неправильно. Дізнайтеся PUK-код в оператора і введіть його в телефоні з цією SIM-карткою.
need-password = Сторінка модема має пароль
need-password-hint = Без пароля модем нічого не показує. Вимкніть пароль на сторінці модема.
open-page = Відкрити сторінку модема
pin = PIN-код
unlock = Розблокувати
pin-attempts = { $count ->
    [1] Остання спроба, далі картка вимагатиме PUK-код.
    *[other] Залишилося спроб: { $count }.
}

## Internet

internet = Мобільний інтернет
internet-roaming = Інтернет у роумінгу
roaming-warning = Оператор може брати окрему плату за інтернет у роумінгу.

## USSD

ussd = USSD-запит
ussd-choice = Ваш вибір
ussd-end = Завершити
ussd-waiting = Очікування відповіді мережі...
ussd-unsupported = Цей модем не підтримує USSD.

## Messages

sms = Повідомлення
sms-write = Написати
sms-new = Нове повідомлення
sms-to = Номер телефону
sms-text = Текст
sms-parts = { $count } SMS
sms-sending = Надсилання...
sms-sent = Надіслано на { $to }
sms-none = Повідомлень немає.
sms-unsupported = Цей модем не підтримує SMS.
sms-reply = Відповісти
sms-delete-question = Видалити це повідомлення назавжди?
sms-from = Повідомлення від { $from }
today = Сьогодні { $time }
yesterday = Вчора { $time }
date = { $day }.{ $month }.{ $year } { $time }

## Errors

error-unreachable = Модем не відповідає.
error-busy = Модем зайнятий іншим запитом.
error-unsupported = Цей модем такого не вміє.
error-no-reply = Мережа не відповіла.
error-denied = Немає дозволу на цю дію.
error-wrong-pin = Неправильний PIN-код.
error-refused = Модем або мережа відмовили.
error-refused-code = Модем або мережа відмовили, код { $code }.
error-send-refused = Мережа не прийняла повідомлення. Перевірте, чи є гроші на рахунку і чи дозволено цьому номеру надсилати SMS.
