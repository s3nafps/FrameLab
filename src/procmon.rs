//! Streaming import for English Process Monitor CSV exports.
use crate::engine::Event;
use std::io::{self, Read};

const DAY: u64 = 86_400_000_000;

// Process Monitor timestamps have 100 ns resolution. Truncate, never round
// forward. The engine does not award hits within the same microsecond.
fn clock(value: &str) -> Option<u64> {
    let mut parts = value.split_ascii_whitespace();
    let mut time = parts.next()?.split(':');
    let mut h = time.next()?.parse::<u64>().ok()?;
    let m = time.next()?.parse::<u64>().ok()?;
    let raw = time.next()?;
    let (seconds, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    let s = seconds.parse::<u64>().ok()?;
    if time.next().is_some()
        || m >= 60
        || s >= 60
        || h >= 24
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if let Some(period) = parts.next() {
        if !(1..=12).contains(&h) || parts.next().is_some() {
            return None;
        }
        h %= 12;
        if period.eq_ignore_ascii_case("PM") {
            h += 12;
        } else if !period.eq_ignore_ascii_case("AM") {
            return None;
        }
    }
    let mut micros = 0;
    for b in fraction.bytes().chain(std::iter::repeat(b'0')).take(6) {
        micros = micros * 10 + u64::from(b - b'0');
    }
    Some(((h * 60 + m) * 60 + s) * 1_000_000 + micros)
}

fn number(detail: &str, field: &str) -> Option<u64> {
    // Thousands separators have no following space, unlike detail fields.
    let raw = detail
        .split(", ")
        .find_map(|s| s.strip_prefix(field))?
        .trim();
    let mut parts = raw.split(',');
    let first = parts.next()?;
    if first.is_empty()
        || !first.bytes().all(|b| b.is_ascii_digit())
        || !parts.all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    raw.replace(',', "").parse().ok()
}

pub fn parse(
    input: impl Read,
    process: &str,
    mut emit: impl FnMut(Event) -> io::Result<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    if process.trim().is_empty() {
        return Err("Provide a Process Monitor process name".into());
    }
    let mut reader = csv::Reader::from_reader(input);
    let headers = reader.headers()?;
    let column = |key: &str| {
        headers
            .iter()
            .position(|h| h == key)
            .ok_or_else(|| format!("Missing Procmon column {key}"))
    };
    let name = column("Process Name")?;
    let operation = column("Operation")?;
    let result = column("Result")?;
    let detail = column("Detail")?;
    let time = column("Time of Day")?;
    let path = column("Path")?;
    let (mut day, mut previous) = (0, 0);
    for (i, record) in reader.records().enumerate() {
        let row = record?;
        if !row[name].eq_ignore_ascii_case(process.trim())
            || &row[operation] != "ReadFile"
            || &row[result] != "SUCCESS"
        {
            continue;
        }
        let invalid = |what: &str| format!("Invalid Procmon {what} at record {}", i + 2);
        let us = clock(&row[time]).ok_or_else(|| invalid("time"))?;
        if us + DAY / 2 < previous {
            day += DAY;
        } else if us < previous {
            return Err(invalid("time order").into());
        }
        previous = us;
        let offset = number(&row[detail], "Offset:").ok_or_else(|| invalid("offset"))?;
        let size = number(&row[detail], "Length:").ok_or_else(|| invalid("length"))?;
        if size != 0 {
            if row[path].is_empty() || offset.checked_add(size).is_none() {
                return Err(invalid("region").into());
            }
            emit(Event::Read {
                us: day + us,
                file: row[path].to_owned(),
                offset,
                size,
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const HEADER: &str = "Time of Day,Process Name,PID,Operation,Path,Result,Detail\r\n";

    #[test]
    fn filter_and_cross_midnight() {
        let data = format!("{HEADER}bad,other.exe,1,ReadFile,x,SUCCESS,x\ninvalid,Game.exe,1,WriteFile,x,SUCCESS,x\ninvalid,Game.exe,1,ReadFile,x,END OF FILE,x\n11:59:59.9999999 PM,Game.exe,1,ReadFile,\"a,b\",SUCCESS,\"Offset: 1,024, Length: 4,096, I/O Flags: Cached\"\n12:00:00.1 AM,Game.exe,1,ReadFile,b,SUCCESS,\"Offset: 2, Length: 16\"\n");
        let mut reads = vec![];
        parse(data.as_bytes(), "game.exe", |event| {
            if let Event::Read {
                us,
                file,
                offset,
                size,
            } = event
            {
                reads.push((us, file, offset, size));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            reads,
            vec![
                (DAY - 1, "a,b".to_string(), 1024, 4096),
                (DAY + 100000, "b".to_string(), 2, 16)
            ]
        );
    }

    #[test]
    fn rejects_bad_data_and_propagates_sink_errors() {
        assert_eq!(clock("14:00:00.00003"), Some(14 * 3600_000_000 + 30));
        assert_eq!(clock("25:00:00"), None);
        assert_eq!(number("Offset: 1,2", "Offset:"), None);
        let data = format!("{HEADER}14:00:00,game,1,ReadFile,b,SUCCESS,\"Offset: 2, Length: 16\"\n13:00:00,game,1,ReadFile,b,SUCCESS,\"Offset: 2, Length: 16\"\n");
        assert!(parse(data.as_bytes(), "game", |_| Ok(())).is_err());
        let err = parse(data.as_bytes(), "game", |_| {
            Err(io::Error::other("sink failed"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "sink failed");
    }
}
