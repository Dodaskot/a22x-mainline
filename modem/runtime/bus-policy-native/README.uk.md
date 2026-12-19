# Перевірка видимих джерел політики системної шини

Збірка R1 використовує `a22x_bus_policy_native::capture_seal()?` для
`inventory.policy` після provision перед select і перед mm-launch.
`capture()?` повертає `[u8;32]` з того самого вимірювання. Відмова на
будь-якому етапі зупиняє поточну перевірку. Бібліотека працює лише від
фіксованого кореня `/`, без параметрів, вибору через середовище,
команд, звернень до шини, procfs чи файлів активації.

## Спільні умови для профілів Debian 13 ARM64

Використано автономні зразки D для dbus 1.16.2-2 та systemd
257.13-1~deb13u1. Окремий платформний доказ має підтвердити саме штатний
`/usr/bin/dbus-daemon --system` із SHA-256
`12be1f31e84f9c1dff01fa2652b3d4ce582b894d3faae470f005da5dac7c5207`.
Він застосовує стандартний `system.conf` без альтернативного шляху.
За документацією цієї збірки і даними її ELF звичайні системні шляхи
мають префікси `/etc:/run` та `/usr/local/share:/usr/share:/usr/share:/lib`.
Додатковий `datadir` повторює `/usr/share`. П’ять різних каталогів
у тому самому порядку перераховує `SERVICE_DIRS`. За файли активації
і канонічний перехід `/lib` до `/usr/lib` відповідає окремий збирач.

Цей модуль підтверджує видиму конфігурацію на момент читання.
Перевірка фактичного ELF, аргументів, стану SELinux ядра, завантаженої
політики процесу та часової послідовності старту залишається відповідальністю
виклику вищого рівня. У затвердженому гостьовому профілі `/etc/selinux`
містить тільки `semanage.conf`. Відсутні `config` і дерево політики,
через яке міг би підключитися `contexts/dbus_contexts`.
Інший вміст або відсутність перевіреного каталогу викликає відмову.

## Підтверджені файли

В обох `system.d`, каталозі джерел BOOT та каталозі SELinux перелік
записів має точно збігатися з погодженим. Імена перевіряються до читання.
Усі джерела є звичайними файлами root:root 0644 з одним посиланням,
від 1 до 32 768 байтів. Компоненти шляху відкриваються відносно
перевіреного дескриптора каталогу без переходу за посиланнями.
Чужий власник, спеціальні біти або право запису групі чи іншим
для батьківських каталогів не допускаються.

Кожен вхід має окремий SHA-256. Точний збіг основного файла фіксує
`standard_system_servicedirs`, чергу обох `includedir` і локальні
включення. Відсутність двох локальних файлів обов’язкова. Жодний
погоджений дочірній файл не додає `servicedir` чи вкладених джерел.
Порядок всередині `includedir` канонізовано за байтами імені.
Два проходи мають збігтися за вмістом та ідентичністю файлів і каталогів.
Наприкінці ще раз перевіряються ідентичності та відсутні шляхи.
Величини inode та часу змін використовуються тільки в межах одного виклику.

## Мінімальна конфігурація Debian 13.8

Нижче повний вхід SHA-256 для першого рядка таблиці. Кодування ASCII,
між полями два пробіли, кожен рядок закінчується LF. Незмінні оригінали
BOOT присутні в усіх профілях. Обидві встановлені політики потрібні
рівно по одному разу, за наведеними повними шляхами або, відповідно,
`/usr/share/dbus-1/system.d/a22x-modemd.conf` і
`/usr/share/dbus-1/system.d/a22x-ofono.conf`. Для інших рядків таблиці
змінюються лише розміщення відповідних рядків у відсортованих каталогах.

```text
a22x-debian-system-policy-v1
service-directory  /etc/dbus-1/system-services
service-directory  /run/dbus-1/system-services
service-directory  /usr/local/share/dbus-1/system-services
service-directory  /usr/share/dbus-1/system-services
service-directory  /lib/dbus-1/system-services
55584a2cb107c689d16b88a53c337d725855c4243c2f437ad4df127f11a95a49  /run/a22x/share/dbus-1/system.d/a22x-modemd.conf
1d3becb1d9ee4c51b336e6b2fb0fe7131c99a6fb87f1b7aae97291b08ccc2bd1  /run/a22x/share/dbus-1/system.d/a22x-ofono.conf
c0a02340950ce376ccee26d58df2c77466c534dcd368b3486b4b6a60d3741f6b  /usr/share/dbus-1/system.conf
absent  /etc/dbus-1/system.conf
includedir  /usr/share/dbus-1/system.d
98e7eb579288791e01081e75b577baf904ff7eb921afa6738158b86e97d034a7  /usr/share/dbus-1/system.d/org.freedesktop.hostname1.conf
9702f64ef33e68a78d9d1cf852b37c1e64cbde16d2eda96ecbf950c03865e6b3  /usr/share/dbus-1/system.d/org.freedesktop.locale1.conf
8c12da23940f6ea80495e47a4d0bf9eece02374ed3a9d1e663932afd0271d46d  /usr/share/dbus-1/system.d/org.freedesktop.login1.conf
3517cb15b466c8e6826c4f4261477ab61ea11c23cbd10c69bfb2f54ef97357cc  /usr/share/dbus-1/system.d/org.freedesktop.network1.conf
001d478086c87eb19f5446311c1177fde7d7ce6dd7787e1e63f49fe9d4438cd2  /usr/share/dbus-1/system.d/org.freedesktop.systemd1.conf
f34b0a017d95991ea8f1409e9abc53346664612982c5d2349b481d471c7de9d7  /usr/share/dbus-1/system.d/org.freedesktop.timedate1.conf
432850740e33674be733f92e7548c6445985c3212302693365b14c50e6956e32  /usr/share/dbus-1/system.d/systemd-localed-read-only.conf
includedir  /etc/dbus-1/system.d
55584a2cb107c689d16b88a53c337d725855c4243c2f437ad4df127f11a95a49  /etc/dbus-1/system.d/a22x-modemd.conf
1d3becb1d9ee4c51b336e6b2fb0fe7131c99a6fb87f1b7aae97291b08ccc2bd1  /etc/dbus-1/system.d/a22x-ofono.conf
absent  /etc/dbus-1/system-local.conf
selinux-root  /etc/selinux
920e2adfc551a81617764f0f07ae25919b53f48556bf83e82fb909bc96d73921  /etc/selinux/semanage.conf
```

| Встановлений MM | Встановлений oFono | Незалежний SHA-256 у PROFILES |
|---|---|---|
| /etc/dbus-1/system.d | /etc/dbus-1/system.d | `969fbb482c6da6047b59d6744ad696a573702476b770bd465dc87ea5b1c094f8` |
| /etc/dbus-1/system.d | /usr/share/dbus-1/system.d | `1ee02a91751c08d4a0a19eb4f80207272739f75179831feb9efc533855964c75` |
| /usr/share/dbus-1/system.d | /etc/dbus-1/system.d | `caf8f25de71685fc6f4888e15b4412f3b6ddd89f3655a86a73c8d9165259c07e` |
| /usr/share/dbus-1/system.d | /usr/share/dbus-1/system.d | `edb0a6d0172d0f09f4a59e8263b6a46b62d21992bddd8b88fd94c8415fd0275d` |

## Конфігурація робочого середовища Debian 13 ARM64

`DESKTOP_PROFILE` має окремий [повний перелік шляхів і SHA-256](desktop-policy.txt).
Його канонічний SHA-256 дорівнює
`e9907853c9e236e93c0257d92bd9e39b3de11c3a4883a4c91a0487481d320421`.
У `/usr/share/dbus-1/system.d` потрібні рівно 31 пакетний файл, у
`/etc/dbus-1/system.d` рівно три пакетні файли та обидві встановлені
політики A22x. До читання цих файлів перевіряється склад обох каталогів.
Усі 24 додаткові файли першого й три додаткові другого потрібні разом.
Перенесення будь-якої політики A22x до каталогу постачальника відхиляється
для цього профілю. Обидва джерела BOOT, основний файл, заборона локальних
включень і склад каталогу SELinux спільні з мінімальною конфігурацією.

Джерела 34 пакетних файлів D-Bus і `semanage.conf` перевірені побайтово
за SHA-256 з 25 окремих архівів Debian. Для 24 архівів застосовано
підписаний індекс trixie ARM64 `main/binary-arm64/Packages.xz` з SHA-256
`5b9a010e6730e4019e90fcb81c92ad59f061955890d691b7d111637d3f8d3dab`.
Для `wpasupplicant` версії `2:2.10-24+deb13u1` застосовано індекс
trixie-security від 11 грудня 2026 року з SHA-256
`0df5daa9c226c01db5898d0506a34a46fabae2153641886ae9f77e55d5f2aa01`.
Під час виконання немає звернень до пакетної бази чи архівів.
Пакетний `org.freedesktop.ModemManager1.conf` у каталозі постачальника
задає права доступу. Він не додає каталогу активації. Окремий збирач
і далі має відхилити сторонню активацію MM або oFono.

## Доповнення й відтворення

Для іншого цільового набору спершу окремо звіряють повні шляхи, власників,
права, байти і всі активні включення за доказами лише для читання.
Нове джерело з іншими каталогами активації вимагає повторного погодження
з перевіркою файлів цих каталогів. Затверджені зміни до точного переліку
та незалежних сум вносять у `src/pins.rs` або `src/desktop.rs`
окремим переглянутим комітом.
Додавання нового файла на цільовій системі автоматично не розширює перелік.

Для розширених тестів під захищеним TMPDIR створюють
`debian13-8-policy` з копіями наведених дев’яти файлів гостьового
зразка за відносними шляхами `usr/share/dbus-1/...` і
`etc/selinux/semanage.conf`. Під тим самим TMPDIR у `desktop-verified`
розміщують копії додаткових 27 файлів із пакунків за їхніми відносними
шляхами з `desktop-policy.txt`. Дані BOOT беруться з
`../portable/policy` лише під час компіляції тестів.
`cargo test --locked --offline -j1 --lib -- --include-ignored --test-threads=1`
виконує повний набір на синтетичних коренях. Без зовнішнього зразка
доступні дев’ять перевірок за замовчуванням.
