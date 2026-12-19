//! Optional D11 history sink. The caller opens the preselected private file
//! independently of the metadata journal and supplies a local timestamp.
use crate::{Alert, Error, Outcome, Result, Service};
use std::fs::File;
use std::io::Write;

fn valid_time(text: &str) -> bool {
    let pattern = b"0000-00-00 00:00:00";
    if text.len() != pattern.len()
        || !text.bytes().zip(pattern).all(|(byte, &mark)| {
            if mark == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == mark
            }
        })
    {
        return false;
    }
    // The syntax above guarantees ASCII, valid byte boundaries and digits.
    let number = |a: usize, b: usize| text[a..b].parse::<u16>().unwrap();
    let year = number(0, 4);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match number(5, 7) {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    (1..=days).contains(&number(8, 10))
        && number(11, 13) < 24
        && number(14, 16) < 60
        && number(17, 19) <= 60
}

impl Service {
    /// At most one append attempt per alert. A single short write or uncertain
    /// sync produces Unknown. History errors do not complete the notification.
    pub fn append_history(
        &self,
        file: File,
        local_time: &str,
        alert: &mut Alert,
    ) -> Result<Outcome> {
        self.current(alert.owner)?;
        let receipt = self.book.reservation(alert.owner, alert.serial)?;
        if alert.history_started
            || (alert.message_serial, alert.channel) != (receipt.serial, receipt.channel)
        {
            return Err(Error::Stale);
        }
        if !valid_time(local_time) {
            return Err(Error::InvalidArgs);
        }
        self.directory.check_history(&file)?;
        let line = format!(
            "{local_time} channel {} serial {:04x}\n{}\n",
            alert.channel, alert.message_serial, alert.body
        );
        alert.history_started = true;
        let mut file = file;
        if file.write(line.as_bytes()).ok() != Some(line.len())
            || file.sync_all().is_err()
            || self.directory.check_history(&file).is_err()
        {
            return Ok(Outcome::Unknown);
        }
        Ok(Outcome::Confirmed)
    }
}
