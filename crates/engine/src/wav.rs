//! Reading WAV files, and writing exports.

/// Interleaved 32-bit float samples.
#[derive(Debug, Clone, PartialEq)]
pub struct FloatWav {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// The kinds of sample that can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Pcm16,
    Pcm24,
    Float32,
}

impl Encoding {
    pub fn bits(self) -> u16 {
        match self {
            Encoding::Pcm16 => 16,
            Encoding::Pcm24 => 24,
            Encoding::Float32 => 32,
        }
    }
}

/// Any WAV that can be read, with interleaved samples where 1.0 is full scale.
/// A 32-bit float holds all three encodings exactly.
#[derive(Debug, Clone, PartialEq)]
pub struct Wav {
    pub rate: u32,
    pub channels: u16,
    pub encoding: Encoding,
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
    let wav = read(bytes)?;
    if wav.encoding != Encoding::Float32 {
        return Err(format!(
            "it has {} channels of {} bits, not 32-bit floats",
            wav.channels,
            wav.encoding.bits()
        ));
    }
    Ok(FloatWav {
        rate: wav.rate,
        channels: wav.channels,
        samples: wav.samples,
    })
}

/// Reads a WAV of 16-bit or 24-bit whole numbers, or 32-bit floats. The error
/// says what is wrong with it.
pub fn read(bytes: &[u8]) -> Result<Wav, String> {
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
                let (rate, channels, encoding) =
                    format.ok_or("its data comes before its format")?;
                let width = usize::from(encoding.bits() / 8);
                if chunk.len() % (width * usize::from(channels)) != 0 {
                    return Err("its last frame is incomplete".to_owned());
                }
                return Ok(Wav {
                    rate,
                    channels,
                    encoding,
                    samples: decode(chunk, encoding),
                });
            }
            _ => {}
        }
        // Chunks start at even offsets.
        rest = after.get(size.next_multiple_of(2)..).unwrap_or_default();
    }
    Err("it has no data".to_owned())
}

fn decode(data: &[u8], encoding: Encoding) -> Vec<f32> {
    match encoding {
        Encoding::Pcm16 => {
            let samples = data.as_chunks::<2>().0.iter();
            samples
                .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32_768.0)
                .collect()
        }
        Encoding::Pcm24 => {
            let samples = data.as_chunks::<3>().0.iter();
            // In the top of 32 bits, so that the sign is right.
            samples
                .map(|&[a, b, c]| i32::from_le_bytes([0, a, b, c]) as f32 / 2_147_483_648.0)
                .collect()
        }
        Encoding::Float32 => {
            let samples = data.as_chunks::<4>().0.iter();
            samples.copied().map(f32::from_le_bytes).collect()
        }
    }
}

/// The sample rate, channel count and encoding.
fn read_format(chunk: &[u8]) -> Result<(u32, u16, Encoding), String> {
    let short = |at: usize| Some(u16::from_le_bytes([*chunk.get(at)?, *chunk.get(at + 1)?]));
    let read = || {
        let mut tag = short(0)?;
        if tag == FORMAT_EXTENSIBLE {
            tag = short(24)?;
        }
        let rate = u32::from(short(4)?) | u32::from(short(6)?) << 16;
        Some((tag, short(2)?, rate, short(14)?))
    };
    let (tag, channels, rate, bits) = read().ok_or("its format is incomplete")?;
    let encoding = match (tag, bits) {
        (FORMAT_PCM, 16) => Some(Encoding::Pcm16),
        (FORMAT_PCM, 24) => Some(Encoding::Pcm24),
        (FORMAT_FLOAT, 32) => Some(Encoding::Float32),
        _ => None,
    };
    match encoding {
        Some(encoding) if channels > 0 => Ok((rate, channels, encoding)),
        _ => Err(format!(
            "it has {channels} channels of {bits} bits in format {tag}, \
             not 16-bit or 24-bit whole numbers or 32-bit floats"
        )),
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
    fn whole_numbers_are_read_back() {
        for (depth, encoding) in [
            (Depth::Sixteen, Encoding::Pcm16),
            (Depth::TwentyFour, Encoding::Pcm24),
        ] {
            let full = depth.full_scale();
            let samples = [-full, -1, 0, 1, full / 2, full - 1];
            let wav = read(&write_pcm(44_100, 2, depth, &samples).unwrap()).unwrap();
            assert_eq!(
                (wav.rate, wav.channels, wav.encoding),
                (44_100, 2, encoding)
            );
            let exact = samples.map(|x| x as f32 / full as f32);
            assert_eq!(wav.samples, exact);
        }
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
