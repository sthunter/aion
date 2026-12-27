//! The parts of Open Sound Control that `scsynth` is controlled with.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// An argument of a message to send.
#[derive(Debug, Clone, Copy)]
pub enum Arg<'a> {
    Int(i32),
    Float(f32),
    Text(&'a str),
    Blob(&'a [u8]),
}

/// Encodes a message.
pub fn message(address: &str, args: &[Arg]) -> Vec<u8> {
    let mut tags = ",".to_owned();
    let mut data = Vec::new();
    for arg in args {
        match arg {
            Arg::Int(value) => {
                tags.push('i');
                data.extend(value.to_be_bytes());
            }
            Arg::Float(value) => {
                tags.push('f');
                data.extend(value.to_be_bytes());
            }
            Arg::Text(value) => {
                tags.push('s');
                data.extend(text(value));
            }
            Arg::Blob(value) => {
                tags.push('b');
                data.extend((value.len() as i32).to_be_bytes());
                data.extend(padded(value.to_vec()));
            }
        }
    }
    [text(address), text(&tags), data].concat()
}

fn text(text: &str) -> Vec<u8> {
    padded([text.as_bytes(), &[0]].concat())
}

fn padded(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

/// Encodes messages that take effect together, at an OSC time: the seconds in
/// the upper 32 bits, and their fraction in the lower. [`NOW`] is at once.
pub fn bundle(time: u64, messages: &[Vec<u8>]) -> Vec<u8> {
    let mut bundle = text("#bundle");
    bundle.extend(time.to_be_bytes());
    for message in messages {
        bundle.extend((message.len() as i32).to_be_bytes());
        bundle.extend(message);
    }
    bundle
}

pub const NOW: u64 = 1;

/// The OSC time of the system's clock, which `scsynth` follows as well.
pub fn now() -> u64 {
    /// From 1900, where OSC time starts, to 1970.
    const UNIX_START: u64 = 2_208_988_800 << 32;
    let unix = SystemTime::now().duration_since(UNIX_EPOCH);
    after(UNIX_START, unix.unwrap_or_default())
}

pub fn after(time: u64, duration: Duration) -> u64 {
    let fraction = (u64::from(duration.subsec_nanos()) << 32) / 1_000_000_000;
    // OSC time starts over in 2036.
    time.wrapping_add(duration.as_secs() << 32)
        .wrapping_add(fraction)
}

pub fn earlier(time: u64, by: Duration) -> u64 {
    time.wrapping_sub(after(0, by))
}

/// How long it is from one OSC time to a later one. 0 if it is not later.
pub fn between(from: u64, to: u64) -> Duration {
    let ticks = to.wrapping_sub(from);
    // The upper half of the range is the past.
    if ticks > u64::MAX / 2 {
        return Duration::ZERO;
    }
    let nanos = ((ticks & 0xffff_ffff) * 1_000_000_000) >> 32;
    Duration::new(ticks >> 32, nanos as u32)
}

/// A received message.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub address: String,
    pub args: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i32),
    /// A 32-bit or 64-bit float.
    Number(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Value {
    pub fn int(&self) -> Option<i32> {
        match self {
            Value::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Value::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(value) => Some(value),
            _ => None,
        }
    }
}

/// Reads one packet. `None` if it is a bundle, or not a message that `scsynth`
/// would send.
pub fn parse(packet: &[u8]) -> Option<Message> {
    let mut rest = packet;
    let address = take_text(&mut rest)?;
    let tags = take_text(&mut rest)?;
    let mut args = Vec::new();
    for tag in tags.strip_prefix(',')?.chars() {
        args.push(match tag {
            'i' => Value::Int(i32::from_be_bytes(take(&mut rest)?)),
            'f' => Value::Number(f32::from_be_bytes(take(&mut rest)?).into()),
            'd' => Value::Number(f64::from_be_bytes(take(&mut rest)?)),
            's' => Value::Text(take_text(&mut rest)?),
            'b' => {
                let size = usize::try_from(i32::from_be_bytes(take(&mut rest)?)).ok()?;
                let blob = rest.get(..size)?.to_vec();
                rest = rest.get(size.next_multiple_of(4)..)?;
                Value::Blob(blob)
            }
            _ => return None,
        });
    }
    Some(Message { address, args })
}

fn take<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
    let (bytes, after) = rest.split_first_chunk()?;
    *rest = after;
    Some(*bytes)
}

fn take_text(rest: &mut &[u8]) -> Option<String> {
    let end = rest.iter().position(|byte| *byte == 0)?;
    let text = String::from_utf8_lossy(&rest[..end]).into_owned();
    *rest = rest.get((end + 1).next_multiple_of(4)..)?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sent_message_reads_back() {
        let args = [
            Arg::Int(-2),
            Arg::Float(0.5),
            Arg::Text("four"),
            Arg::Blob(&[1, 2, 3, 4, 5]),
            Arg::Text(""),
        ];
        let packet = message("/abc", &args);
        assert_eq!(packet.len() % 4, 0);
        let expected = Message {
            address: "/abc".to_owned(),
            args: vec![
                Value::Int(-2),
                Value::Number(0.5),
                Value::Text("four".to_owned()),
                Value::Blob(vec![1, 2, 3, 4, 5]),
                Value::Text(String::new()),
            ],
        };
        assert_eq!(parse(&packet), Some(expected));
        // No prefix of it is a message, and none makes it panic.
        for end in 0..packet.len() {
            assert_eq!(parse(&packet[..end]), None, "{end}");
        }
    }
}
