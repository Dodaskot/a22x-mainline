//! Match the text contract of a22x-sim 0.2.1 using only sanitized values.
use super::json::Value;
use std::fmt::Write as _;

pub(super) fn text(result: &Value) -> String {
    let mut output = String::new();
    macro_rules! line {($($tokens:tt)*)=>{writeln!(output,$($tokens)*).expect("write string")};}
    let s = result.get("live");
    let state = s.text("state").unwrap_or("UNAVAILABLE");
    match state {
        "LIVE" | "RUNTIME_ENDED" | "LIFECYCLE_UNKNOWN" => {
            if state == "RUNTIME_ENDED" {
                line!("SIM1 · RUNTIME_ENDED · Сеанс модема завершено. Нижче — підсумок цього запуску.");
            } else if state == "LIFECYCLE_UNKNOWN" {
                line!("SIM1 · LIFECYCLE_UNKNOWN · Тривалість роботи модема невідома. Нижче — показання драйвера.");
            }
            let presence = s.get("presence");
            let status = s.get("status");
            let identifier = presence.text("identifier").unwrap_or("UNAVAILABLE");
            let message = match identifier {
                "READ" => "Модем повідомив ідентифікатор SIM1.",
                "NO_REPORT" => "Модем ще не повідомив ідентифікатор SIM1.",
                _ => "Стан ідентифікатора недоступний.",
            };
            line!("SIM1 · {identifier} · {message}");
            line!(
                "Тип картки: {}. Стан із повідомлення модема: {}. Відповідь на запит стану: {}.",
                presence.text("card_type").unwrap_or("UNAVAILABLE"),
                status.text("card_status").unwrap_or("UNAVAILABLE"),
                status.text("query").unwrap_or("UNAVAILABLE")
            );
        }
        "NO_LIVE_MODEM" => line!("SIM1 · NO_LIVE_MODEM · Активний модемний драйвер відсутній."),
        "NO_ENDPOINTS" => {
            line!("SIM1 · NO_ENDPOINTS · Драйвер присутній, файли стану картки ще недоступні.")
        }
        _ => line!("SIM1 · UNAVAILABLE · Свіже показання недоступне."),
    }
    if result.text("source") == Some("collector") {
        line!("Служба зчитала стан {} (UTC).", s.text("utc").unwrap_or(""));
    }
    let atr = s.get("atr");
    if atr.flag("valid") {
        line!(
            "Модем підтвердив коректну відповідь ATR для SIM1 ({} байт).",
            atr.get("bytes")
        );
    } else if let Some(result) = atr.text("result") {
        line!("Стан запиту ATR у цьому сеансі — {result}.");
    }
    let saved = result.get("atr_history").get("last_observation");
    if atr == &Value::Null {
        if let (Some(kind), Some(utc)) = (saved.get("report").text("result"), saved.text("utc")) {
            line!("Останній збережений результат ATR для SIM1 — {kind} ({utc}).");
        }
    }
    let latest = result.get("uicc_file_history").get("last_attempt");
    if let (Some(kind), Some(utc)) = (latest.get("report").text("result"), latest.text("utc")) {
        if kind == "FILE_READ" {
            line!("Модем підтвердив читання файла EF_ICCID. Запис служби від {utc}.");
        } else {
            line!("Остання перевірка читання файла SIM: {kind} ({utc}).");
        }
    }
    let old = result.get("last_verified_identifier_read");
    if let (Some(utc), Some(boot), Some(ns)) = (
        old.text("utc"),
        old.text("boot_id"),
        old.number("boottime_ns"),
    ) {
        line!("Попереднє повідомлення модема про ідентифікатор SIM1 отримано {utc} (UTC), boot {boot}, {:.3} с після завантаження.",ns as f64/1e9);
    } else {
        line!("Збережених повідомлень модема про ідентифікатор SIM1 ще немає.");
    }
    output
}
