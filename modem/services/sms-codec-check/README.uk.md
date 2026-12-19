# Перевірка дев’яти функцій a22x_sms.py

Малий сумісний API використовує кодеки з інтеграційної гілки. Для MM зберігаються наявні точки входу `a22x_sms_core::State` та `a22x_inbox_core`. Пакет не додає робочого процесу чи обов’язкової залежності до MM. Python потрібний лише для порівняння. `examples/check.rs` запускається окремо на синтетичних даних.

| Функція Python | Відповідність Rust |
|---|---|
| `septets` | Лінивий ітератор зі зсувом у бітах і доповненням відсутніх бітів нулями. Для повних полів результат також перевіряється через `a22x_gsm_codec::unpack`. |
| `gsm` | Публічний псевдонім `a22x_gsm_codec::decode`. Включає невідомі пари й кінцевий ESC. |
| `number` | Довжина адреси в напівоктетах, тип адреси, цифри або GSM-ім’я. |
| `bcd` | Окремий перетворювач сирих ASCII-пар зі зміною порядку напівоктетів і доповненням F. |
| `pack7` | Сирі семибітні коди та початкове заповнення у бітах. |
| `to7` | Застосовує `a22x_telephony::gsm::character` до всього рядка, повертає `None` для UCS-2. |
| `relative_validity` | Безпосередньо `a22x_telephony::sms_submit::relative_validity`. |
| `encode` | Безпосередньо `a22x_telephony::sms_submit::encode`. Параметри через `SmsOptions::new`, номер об’єднання в молодшому байті `ref`. |
| `decode` | Безпосередньо `a22x_inbox_core::decode`. `Ok(None)` позначає інший тип TPDU. `timestamp` поєднує Python `time` і `tz`, а `group` містить дані для `part`. |

Порівнюються сирі ASCII-пари, усі пари семибітних кодів, зміщення, кодування символів, адреси, 635040 допустимих строків дії, кожний байт TPDU та поля декодованих записів. У тесті повного шляху `Send` формує частини на початковій SIM. Стенд звіряє їх із Python, підтверджує кожну синтетично, передає відповідні SMS-DELIVER до inbox-core у зворотному порядку й перевіряє одержаний текст, адресата, власника, порядок частин та публікацію в Backend.

Сирі помічники мають типи домену SMS. Довжина адреси та заповнення мають тип `u8`, один септет належить діапазону 0–127. Помічник `bcd` зберігає особливості старого розбору ASCII-пар, включно зі знаковим нулем. Номери для подання перевіряє `sms_submit::encode`, допускаючи лише 1–20 десяткових ASCII-цифр і необов’язковий початковий плюс. Перевірка отриманих кадрів вимагає узгоджених довжин і коректного UDH. Окремі негативні проби рахують випадки, де Python пропускає пошкодження, а Rust повертає `Error::Protocol`. Ці проби не входять до числа збігів.

## Відтворення

Потрібні сусідні каталоги `native`, `gsm-codec`, `inbox-core`, `sms-core` та `modem-userspace` з інтеграційного дерева. Запустіть із каталогу цього пакета після налаштування оточення ролі.

```bash
cargo fmt --check
cargo clippy --locked --offline --all-targets --jobs 1 -- -D warnings
cargo test --locked --offline --jobs 1
cargo test --locked --offline --jobs 1 --release --test helpers
cargo build --locked --offline --release --jobs 1 --example check
python3 -I -S -B tests/differential.py "$CARGO_TARGET_DIR/release/examples/check"

rust_arm64
cargo test --locked --offline --jobs 1 --all-targets
cargo test --locked --offline --jobs 1 --release --test helpers
cargo build --locked --offline --release --jobs 1 --example check
python3 -I -S -B tests/differential.py "$CARGO_TARGET_DIR/$CARGO_BUILD_TARGET/release/examples/check" --sysroot "$PKG_CONFIG_SYSROOT_DIR"
```

Стенд перевіряє SHA-256 `a22x_sms.py` і перелік його функцій до виконання. Вектори передаються в пам’яті, у звіт потрапляють лічильники й хеші. Апаратну доставку не перевірено.
