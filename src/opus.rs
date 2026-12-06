//! Opus support. rodio's built-in symphonia decoder has no Opus codec, so Ogg/Opus
//! files are decoded here with symphonia's Ogg demuxer plus libopus.

use rodio::{ChannelCount, SampleRate, Source};
use std::num::NonZero;
use std::path::Path;
use std::time::Duration;
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia_adapter_libopus::OpusDecoder;

pub struct OpusSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    samples: Vec<f32>,
    pos: usize,
    channels: ChannelCount,
    sample_rate: SampleRate,
    total_duration: Option<Duration>,
}

impl OpusSource {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("Datei nicht lesbar: {e}"))?;
        let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        hint.with_extension("ogg");
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| format!("Format nicht unterstützt: {e}"))?;
        let track = format
            .tracks()
            .iter()
            .find(|t| {
                matches!(&t.codec_params,
                    Some(symphonia::core::codecs::CodecParameters::Audio(params))
                    if params.codec == CODEC_ID_OPUS
                )
            })
            .ok_or("Keine Opus-Spur gefunden")?;

        let audio_params = track
            .codec_params
            .as_ref()
            .and_then(|cp| cp.audio())
            .ok_or("Ungültige Audio-Parameter")?;

        let mut registry = CodecRegistry::new();
        registry.register_audio_decoder::<OpusDecoder>();
        let decoder = registry
            .make_audio_decoder(audio_params, &AudioDecoderOptions::default())
            .map_err(|e| format!("Opus-Decoder: {e}"))?;

        let channels = audio_params
            .channels
            .as_ref()
            .and_then(|c| NonZero::new(c.count() as u16))
            .ok_or("Unbekannte Kanalzahl")?;
        // Opus gibt intern immer 48 kHz aus
        let sample_rate = NonZero::new(48_000).expect("48000 ist nicht null");

        let total_duration = track
            .time_base
            .zip(track.num_frames)
            .and_then(|(tb, n)| {
                let ts = symphonia::core::units::Timestamp::try_from(n).ok()?;
                let time = tb.calc_time(ts)?;
                let secs = time.as_secs();
                let nanos = (time.as_nanos() % 1_000_000_000) as u32;
                Some(Duration::new(secs as u64, nanos))
            })
            .filter(|d: &Duration| !d.is_zero());

        Ok(Self {
            track_id: track.id,
            format,
            decoder,
            samples: Vec::new(),
            pos: 0,
            channels,
            sample_rate,
            total_duration,
        })
    }

    /// Decodes the next packet into `samples`. Returns false at end of stream.
    fn refill(&mut self) -> bool {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return false, // End of stream
                // Anything unrecoverable: end the track.
                Err(_) => return false,
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let num_channels = decoded.spec().channels().count();
                    if num_channels != self.channels.get() as usize {
                        // Channel layout changes mid-stream are not supported by our span model.
                        return false;
                    }
                    let frames = decoded.frames();
                    if frames == 0 {
                        continue;
                    }

                    let total_samples = frames * num_channels;
                    self.samples.resize(total_samples, 0.0);
                    decoded.copy_to_slice_interleaved(&mut self.samples);
                    self.pos = 0;
                    return true;
                }
                // Corrupt packet: skip it and keep going.
                Err(Error::DecodeError(_)) => continue,
                Err(_) => return false,
            }
        }
    }
}

impl Iterator for OpusSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(&s) = self.samples.get(self.pos) {
                self.pos += 1;
                return Some(s);
            }
            if !self.refill() {
                return None;
            }
        }
    }
}

impl Source for OpusSource {
    fn current_span_len(&self) -> Option<usize> {
        // Channel count and sample rate are constant for the whole stream.
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let target = self.total_duration.map_or(pos, |d| pos.min(d));
        let secs = target.as_secs();
        let nanos = target.subsec_nanos();
        let time = symphonia::core::units::Time::try_new(secs as i64, nanos).ok_or_else(|| {
            rodio::source::SeekError::Other(std::sync::Arc::new(
                symphonia::core::errors::Error::DecodeError("Invalid time".into()),
            ))
        })?;
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| rodio::source::SeekError::Other(std::sync::Arc::new(e)))?;
        self.decoder.reset();
        self.samples.clear();
        self.pos = 0;
        Ok(())
    }
}
