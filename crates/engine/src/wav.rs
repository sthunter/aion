//! Reading the WAV files that `scsynth` renders, and writing exports.

/// Interleaved 32-bit float samples.
#[derive(Debug, Clone, PartialEq)]
pub struct FloatWav {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Bits per sample of a WAV of whole numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Sixteen,
    TwentyFour,
}

impl Depth {
    pub fn bits(self) -> u16 {
        match self {
            Depth::Sixteen => 16,
            Depth::TwentyFour => 24,
        }
    }

    /// The step count from silence to full scale.
    pub fn full_scale(self) -> i32 {
        1 << (self.bits() - 1)
    }
}

const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
/// The real format is the first two bytes of the sub-format.
const FORMAT_EXTENSIBLE: u16 = 0xfffe;

/// Reads a WAV of 32-bit floats. The error says what is wrong with it.
pub fn read_float(bytes: &[u8]) -> Result<FloatWav, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("it is not a WAV file".to_owned());
    }
    let mut format = None;
    let mut rest = &bytes[12..];
    while let Some((header, after)) = rest.split_first_chunk::<8>() {
        let [a, b, c, d, size @ ..] = *header;
        let size = u32::from_le_bytes(size) as usize;
        let chunk = after
            .get(..size)
            .ok_or_else(|| "it ends too early".to_owned())?;
        match &[a, b, c, d] {
            b"fmt " => format = Some(read_format(chunk)?),
            b"data" => {
                let (rate, channels) = format.ok_or("its data comes before its format")?;
                let (samples, extra) = chunk.as_chunks::<4>();
                if !extra.is_empty() || samples.len() % usize::from(channels) != 0 {
                    return Err("its last frame is incomplete".to_owned());
                }
                return Ok(FloatWav {
                    rate,
                    channels,
                    samples: samples.iter().copied().map(f32::from_le_bytes).collect(),
                });
            }
            _ => {}
        }
        // Chunks start at even offsets.
        rest = after.get(size.next_multiple_of(2)..).unwrap_or_default();
    }
    Err("it has no data".to_owned())
}

/// The sample rate and channel count.
fn read_format(chunk: &[u8]) -> Result<(u32, u16), String> {
    let short = |at: usize| Some(u16::from_le_bytes([*chunk.get(at)?, *chunk.get(at + 1)?]));
    let read = || {
        let mut tag = short(0)?;
        if tag == FORMAT_EXTENSIBLE {
            tag = short(24)?;
        }
        let rate = u32::from(short(4)?) | u32::from(short(6)?) << 16;
        Some((tag, short(2)?, rate, short(14)?))
    };
    match read() {
        Some((FORMAT_FLOAT, channels @ 1.., rate, 32)) => Ok((rate, channels)),
        Some((tag, channels, _, bits)) => Err(format!(
            "it has {channels} channels of {bits} bits in format {tag}, not 32-bit floats"
        )),
        None => Err("its format is incomplete".to_owned()),
    }
}

/// A WAV of interleaved whole numbers, which must fit in `depth`.
pub fn write_pcm(
    rate: u32,
    channels: u16,
    depth: Depth,
    samples: &[i32],
) -> Result<Vec<u8>, String> {
    let width = depth.bits() / 8;
    let frame = channels * width;
    let size = samples.len() * usize::from(width);
    let padding = size % 2;
    let riff_size = u32::try_from(36 + size + padding).map_err(|_| "it is over 4 GB".to_owned())?;

    let mut bytes = Vec::with_capacity(44 + size + padding);
    bytes.extend(b"RIFF");
    bytes.extend(riff_size.to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(FORMAT_PCM.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(frame)).to_le_bytes());
    bytes.extend(frame.to_le_bytes());
    bytes.extend(depth.bits().to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((size as u32).to_le_bytes());
    for sample in samples {
        bytes.extend(&sample.to_le_bytes()[..usize::from(width)]);
    }
    bytes.resize(bytes.len() + padding, 0);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_are_little_endian_after_the_header() {
        let wav = write_pcm(48000, 2, Depth::TwentyFour, &[1, -2, 0x7f_ffff, -0x80_0000]).unwrap();
        assert_eq!(wav.len(), 44 + 12);
        assert_eq!(wav[4..8], 48u32.to_le_bytes());
        assert_eq!(wav[28..32], 288_000u32.to_le_bytes());
        assert_eq!(
            wav[44..],
            [1, 0, 0, 0xfe, 0xff, 0xff, 0xff, 0xff, 0x7f, 0, 0, 0x80]
        );
    }

    #[test]
    fn a_float_wav_is_read_past_other_chunks() {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x03\0\x02\0".to_vec();
        wav.extend(48000u32.to_le_bytes());
        wav.extend([0, 0, 0, 0, 8, 0, 32, 0]);
        wav.extend(b"odd \x01\0\0\0x\0data\x08\0\0\0");
        wav.extend(0.5f32.to_le_bytes());
        wav.extend(f32::NAN.to_le_bytes());
        let read = read_float(&wav).unwrap();
        assert_eq!((read.rate, read.channels), (48000, 2));
        assert_eq!(read.samples[0], 0.5);
        assert!(read.samples[1].is_nan());

        assert!(read_float(&wav[..wav.len() - 1]).is_err());
        assert!(read_float(b"RIFF").is_err());
        let whole = write_pcm(48000, 1, Depth::Sixteen, &[0]).unwrap();
        assert!(read_float(&whole).unwrap_err().contains("16 bits"));
    }
}
