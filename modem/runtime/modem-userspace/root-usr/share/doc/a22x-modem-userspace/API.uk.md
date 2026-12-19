# Телефонні функції для Mainline Shell та інших клієнтів

Контракт V5, редакція 1. У режимі PERSIM служба a22x-modemd надає сумісні інтерфейси ModemManager на системній шині. Це окрема реалізація, яка володіє іменем `org.freedesktop.ModemManager1`. Її можна обрати у standalone-профілі. Інтеграція як модуль штатного ModemManager та одночасне керування сторонніми модемами залишаються відкритими. Ім’я на шині має одного власника. Не зупиняйте інші служби з клієнта.

## Перший запуск

[Приклад mm_lines.py](examples/mm_lines.py) використовує Python 3, PyGObject та Gio. Обидві команди лише читають доступні інтерфейси. Друга чекає подій і виводить тип події та шлях модема без номера й тексту.

```sh
python3 examples/mm_lines.py
python3 examples/mm_lines.py --watch
```

Запускайте команди з каталогу документації. На встановленій системі шлях до прикладу всередині цього пакета — `/usr/share/doc/a22x-modem-userspace/examples/mm_lines.py`. Якщо джерелом є тільки BOOT, документацію можна використовувати з вихідного дерева.

1. Отримайте поточне унікальне ім’я служби. Підпишіться на NameOwnerChanged та події ObjectManager. Виклики адресуйте зафіксованому власнику без автоактивації.
2. Прочитайте `org.freedesktop.DBus.ObjectManager.GetManagedObjects()` на `/org/freedesktop/ModemManager1`. Для кожного [Modem](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Modem.html) подивіться `Sim`, `State`, `UnlockRequired` та набір інтерфейсів. Шлях `/` означає відсутність зв’язку з об’єктом картки. [Sim.Active](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Sim.html) описує активність SIM у модемі. Окремо перевіряйте реєстрацію, тип мережі та обмеження конкретної операції.
3. Надайте користувачу вибір рядка. Назва моделі, порядок переліку та остання цифра шляху не визначають номер слота. Навіть коли обидва оператори однакові або відсутні ідентифікатори, це дві окремі лінії. У профілі A22x з двома пристроями NM поле PrimaryPort має значення `a22x-sim1` та `a22x-sim2`. Значення SimIdentifier тут є позначками слотів, їх не можна використовувати як ICCID чи як доказ незмінності картки.
4. Після видалення об’єкта, зміни Sim або блокування скасуйте локальний вибір. Після зміни власника закрийте клієнт і виконайте нове виявлення. Не переносіть дію на інший модем.

## Вибір, дзвінок і SMS

Приклад нижче показує обробники трьох окремих дій у застосунку. Для дзвінка і SMS потрібне окреме явне рішення користувача. Функції не виконуються під час імпорту або переліку ліній.

```python
from gi.repository import Gio
from mm_lines import Lines, VOICE, MESSAGES

def incoming(line, kind, child):
    # Зберігайте прив’язку події до line. Не виводьте особисті дані.
    print(line.modem, kind)

client = Lines(Gio.bus_get_sync(Gio.BusType.SYSTEM, None), incoming)
choices = {line.modem: line for line in client.scan()}

def on_dial(selected_path, number):
    line = choices[selected_path]
    if VOICE in line.interfaces:
        return client.dial(line, number)

def on_send(selected_path, number, text):
    line = choices[selected_path]
    if MESSAGES in line.interfaces:
        return client.send(line, number, text)
```

Передайте в selected_path саме шлях вибраного рядка. Обробляйте `LineChanged` та `GLib.Error`, закривайте `client.close()` при завершенні. Приклад використовує синхронні операції у власному контексті GLib. У графічній програмі тримайте цей контекст і блокувальні операції поза потоком малювання. Для постійного спостереження потрібен цикл подій, як у режимі `--watch`.

| Дія | Послідовність і результат |
|---|---|
| Вихідний виклик | [Modem.Voice.CreateCall(a{sv}) → o](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Modem.Voice.html) з `number:s` публікує чернетку. Перевірте, що повернутий шлях входить до `Voice.Calls` саме обраного модема. Один [Call.Start()](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Call.html) починає набір. Відповідь на Start ще не підтверджує активну розмову. Спостерігайте за State й StateChanged. |
| Вхідний виклик | Під час CallAdded збережіть шлях модема-джерела. Перевірте напрямок і стан об’єкта Call. Використовуйте Accept або Hangup саме на ньому. Не транслюйте команду на всі лінії. |
| Вихідне повідомлення | [Modem.Messaging.Create(a{sv}) → o](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Modem.Messaging.html) приймає `number:s` та `text:s`. Після Added з received=false підтвердьте членство в Messages і зробіть один [Sms.Send()](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Sms.html). Підтвердження подання всіх частин означає SENT. Доставку адресату слід перевіряти окремо. |
| Вхідне повідомлення | Для Added з received=true перевіряйте State. RECEIVING може передувати останньому сегменту. Покажіть повідомлення один раз після RECEIVED. У прикладі це відстежує PropertiesChanged. Історію читайте з Messages окремо від сигналів. |
| USSD | Для [Modem.Modem3gpp.Ussd](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd.html) Initiate(s) повертає відповідь мережі. Лише USER_RESPONSE дає підставу для Respond(s). Cancel стосується діалогу цієї SIM. Одночасно можливий один діалог. |

Помилки `org.freedesktop.ModemManager1.Error.Core.*` поширюються на конкретну операцію. WrongState потребує звірки стану, InProgress означає вже розпочату дію, Unsupported повідомляє про недоступну можливість, InvalidArgs про неправильні аргументи. Після втрати зв’язку, Timeout, Aborted чи невідомого результату не повторюйте команду автоматично. Чернетка після помилки Send не доводить, що запит не потрапив у мережу. Не видаляйте її автоматично.

## Мобільні дані та спільний радіоканал

- Єдиний канал інтернету обслуговує одну SIM. `/etc/a22x/data-sim` зі значенням 1 або 2 фіксує вибір. При відсутньому файлі початковий вибір — SIM1. Некоректний чи недоступний файл блокує нове з’єднання. GNOME Settings може змінювати перевагу через метрики прив’язаних профілів NM. Автоматичного переходу на іншу SIM після втрати PS немає.
- [Simple.Connect(a{sv})](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Modem.Simple.html) на обраній лінії передає клієнту параметри вже відкритої сесії. Якщо канал не відповідає вибору, клієнт отримує WrongState. `Simple.Disconnect(o)` приймає власний шлях або `/` для всіх сесій цього модема. З’єднання іншої SIM не є його ціллю.
- Є один виняток під час першого підключення SIM2. Коли вибрано саме цю SIM, сервер може зачекати до 100 с на її канал у межах початкового запиту NetworkManager. Умова — пристрій у стані [PREPARE](https://www.networkmanager.dev/docs/api/latest/nm-dbus-types.html) та [активне підключення](https://www.networkmanager.dev/docs/api/latest/gdbus-org.freedesktop.NetworkManager.Connection.Active.html) з профілем, прив’язаним до SIM2. Поки запит чинний, другий запуск через nmcli виключений. Після зміни власника, пристрою, версії профілю чи SIM клієнт отримує відмову. Скасування завершує очікування. Прикладні клієнти зберігають негайну відповідь про недоступний канал.
- Від редакції 1 перевіряються `allow-roaming:b` або `roaming-allowance:u`, а також `ip-type:u`. Зіставляйте [SupportedIpFamilies](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Modem.html) і [фактичну конфігурацію Bearer](https://www.freedesktop.org/software/ModemManager/api/latest/gdbus-org.freedesktop.ModemManager1.Bearer.html). Значення [MMBearerIpFamily](https://www.freedesktop.org/software/ModemManager/api/latest/ModemManager-Flags-and-Enumerations.html#MMBearerIpFamily) 1, 2 та 4 означають відповідно IPv4, IPv6 та подвійний стек. Маска можливостей 7 не є окремим запитом. Обмеження лише на партнерський роумінг не реалізовано.
- Інтернет-канали належать модему. Створення й видалення додаткових bearer через CreateBearer і DeleteBearer не підтримуються. Клієнт не може довільно замінити профіль підключення, адресу точки доступу чи облікові дані вже відкритої сесії. Окремий MMS-канал керується своїм обробником.
- `/etc/a22x/voice-sim` задає перевагу для єдиної реєстрації IMS. `/etc/a22x/sms-sim` стосується сумісності зі старими клієнтами. Для явного вибору обох ліній потрібні `A22X_SIM2_AUTOMATIC=1`, `A22X_PERSIM=1` та вимкнений `A22X_PERSIM_LEGACY_SMS`. Два об’єкти NM надає `A22X_SIM2_NMDEV=1`.
- DSDS використовує спільний радіоканал. Дві одночасні незалежні розмови, подвійна реєстрація IMS і доступність другої SIM протягом кожної розмови не гарантуються. Перевіряйте A22xCallManagement і A22xCanHold перед розширеними діями. Наявність мережевої реєстрації не доводить наявності VoLTE.

## oFono та додаткові можливості

Якщо профіль надає `org.ofono`, отримайте модеми через `org.ofono.Manager.GetModems()` на `/`. Перевіряйте набір Interfaces та слухайте ModemAdded, ModemRemoved і PropertyChanged. Для кожної лінії доступність SimManager, NetworkRegistration, VoiceCallManager, MessageManager та SupplementaryServices може змінюватися. Dial і [SendMessage](https://kernel.googlesource.com/pub/scm/network/ofono/ofono/+/master/doc/messagemanager-api.txt) мають власний життєвий цикл oFono. Не дублюйте ту саму операцію через MM. Реалізацію Telepathy чи повну придатність клієнтів Lomiri це не засвідчує.

[ModemAuthority1](ModemAuthority1.uk.md) — окремий версіонований службовий контракт для адаптера oFono з перевіркою покоління. Клієнт Mainline Shell його не потребує. Наявне розширення `org.a22x.CallAudio` на кореневому шляху MM керує поточним звуком. Перевіряйте Introspect перед SetSpeaker, SetMute чи SetBluetooth. Властивості BluetoothRequested, BluetoothBlocked і BluetoothActive розрізняють запит, блокування та фактичний стан. Успішна відповідь не доводить якість двостороннього аудіо.

## Межі перевірки

На телефоні з BOOT fd128e7 перевірено автоматичне виявлення обох ліній від звичайного користувача цим прикладом та окремим list-modems з oFono 2.19. Виявлено розбіжність між заявленою підтримкою IPv6 та активним IPv4. На цій збірці ще немає пізніших виправлень роумінгу, вибору IP, перевірки покоління USSD, синхронізації SMS та нового службового контракту.

Дзвінки й SMS у прикладі перевірялися тільки на приватній шині із синтетичним транспортом. Вона також покриває обидві SIM, події, втрату вибору між створенням об’єкта й відправленням та зміну власника. Підтвердження на реальній мережі для цієї редакції ще потрібне.
