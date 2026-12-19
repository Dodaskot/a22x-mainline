//! Test executable only. Fixed binary stdin/stdout framing keeps untrusted
//! text out of diagnostic messages. No device, service or filesystem access.
#![forbid(unsafe_code)]
use a22x_telephony::{
    backend::SmsOptions,
    sms_submit::{self, Submission},
    Error,
};
use std::io::{self, BufReader, BufWriter, Read, Write};

struct Record {
    address: String,
    text: String,
    reference: u8,
    minutes: Option<u32>,
    report: bool,
}
fn read<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut buffer = [0; N];
    input.read_exact(&mut buffer)?;
    Ok(buffer)
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn string(input: &mut impl Read, n: usize) -> io::Result<String> {
    let mut bytes = vec![0; n];
    input.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| invalid())
}
impl Record {
    fn read(input: &mut impl Read) -> io::Result<Self> {
        let [n, reference, report] = read(input)?;
        let size = u32::from_le_bytes(read(input)?) as usize;
        let minutes = u32::from_le_bytes(read(input)?);
        if n > 128 || report > 1 || size > 4 * sms_submit::MAX_CHARACTERS + 4 {
            return Err(invalid());
        }
        Ok(Self {
            address: string(input, n as usize)?,
            text: string(input, size)?,
            reference,
            minutes: (minutes != u32::MAX).then_some(minutes),
            report: report != 0,
        })
    }
    fn encode(&self) -> Result<Submission, Error> {
        sms_submit::encode(
            &self.address,
            &self.text,
            self.reference,
            SmsOptions::new(self.minutes, self.report)?,
        )
    }
}

fn benchmark(input: &mut impl Read, out: &mut impl Write, n: u16) -> io::Result<()> {
    if !(1..=64).contains(&n) {
        return Err(invalid());
    }
    let mut corpus = Vec::new();
    for _ in 0..n {
        let record = Record::read(input)?;
        if record.text.len() > 4096 {
            return Err(invalid());
        }
        corpus.push(record);
    }
    out.write_all(b"READY\n")?;
    out.flush()?;
    for _ in 0..10 {
        let rounds = u16::from_le_bytes(read(input)?);
        if rounds == 0 {
            return Ok(());
        }
        if rounds > 1024 {
            return Err(invalid());
        }
        let (mut count, mut bytes) = (0u64, 0u64);
        for _ in 0..rounds {
            for record in &corpus {
                let encoded = std::hint::black_box(record.encode().map_err(|_| invalid())?);
                count += encoded.units().len() as u64;
                bytes += encoded
                    .units()
                    .iter()
                    .map(|part| part.len() as u64)
                    .sum::<u64>();
            }
        }
        out.write_all(&count.to_le_bytes())?;
        out.write_all(&bytes.to_le_bytes())?;
        out.flush()?;
    }
    Err(invalid())
}

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().ok_or_else(invalid)?;
    if args.next().is_some() {
        return Err(invalid());
    }
    let mut out = BufWriter::new(io::stdout().lock());
    if mode == "--validity-v1" {
        for m in 1..=635040 {
            out.write_all(&[sms_submit::relative_validity(m).map_err(|_| invalid())?])?;
        }
        return out.flush();
    }
    let mut input = BufReader::new(io::stdin().lock());
    let count = u16::from_le_bytes(read(&mut input)?);
    if mode == "--benchmark-v1" {
        return benchmark(&mut input, &mut out, count);
    }
    if mode != "--compare-v1" {
        return Err(invalid());
    }
    for _ in 0..count {
        let request = Record::read(&mut input)?;
        match request.encode() {
            Ok(sms) => {
                out.write_all(&[sms.units().len() as u8])?;
                for part in sms.units() {
                    out.write_all(&[part.len() as u8])?;
                    out.write_all(part)?;
                }
            }
            Err(Error::InvalidArgs) => out.write_all(&[0])?,
            Err(_) => return Err(invalid()),
        }
    }
    if input.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    out.flush()
}
