//! Measurements for casting samples.
//!
//! An agent has no ears. When it offers two to four candidate voices to the
//! user (the casting round described in the wiki page
//! `concepts/voice-casting-and-stability`), the numbers next to each sample are
//! the only thing it can compare itself, and they must be honest: the measures
//! narrow the choice down, the ear decides.
//!
//! Four numbers, all measured on the audio the engine actually wrote:
//!
//! - duration, from the samples (not from a side channel);
//! - characters per second, the same quantity the book's rate guard uses, so a
//!   candidate that is slow here will be slow in the audiobook too;
//! - the mean level of the speech (frames near the loudest, pauses excluded),
//!   reusing [`crate::loudness::measure_speech`];
//! - the median voice pitch (f0), estimated by normalised autocorrelation over
//!   the voiced frames. This is the one measure that does not exist elsewhere in
//!   the app; it is what lets a machine tell "this voice is lower" without
//!   inventing authority about how it sounds.

use std::path::Path;

use anyhow::{bail, Context, Result};

/// Pitch search range, in Hz: below 60 Hz nothing speaks, above 400 Hz nothing
/// speaks either. Keeping the range narrow is what makes the search cheap and
/// unambiguous.
pub const MIN_F0_HZ: f64 = 60.0;
pub const MAX_F0_HZ: f64 = 400.0;

/// Analysis window and hop for the pitch search, in seconds.
const WINDOW_SECONDS: f64 = 0.04;
const HOP_SECONDS: f64 = 0.02;
/// Sample rate the pitch search runs at. Decimating first turns a 44.1 kHz
/// signal into something whose autocorrelation is affordable; the fundamental
/// of a speaking voice is well below this rate.
const ANALYSIS_RATE_HZ: f64 = 8_000.0;
/// A frame quieter than this below the loudest one is a pause, and a pause has
/// no pitch: the same 20 dB rule `measure_speech` uses for the level.
const SILENCE_DB_BELOW_PEAK: f64 = 20.0;
/// Normalised autocorrelation a frame must reach to count as voiced. Unvoiced
/// speech (sibilants, breaths) stays well below this.
const VOICING_THRESHOLD: f64 = 0.3;
/// Fewer voiced frames than this and the median means nothing.
const MIN_VOICED_FRAMES: usize = 5;

/// What one candidate sample measures.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Sample {
    /// Duration of the file, in seconds.
    pub seconds: f64,
    /// Characters of the passage divided by the duration.
    pub chars_per_second: f64,
    /// Mean level of the speech, in dBFS. `None` when nothing was spoken.
    pub level_dbfs: Option<f64>,
    /// Absolute peak, in dBFS.
    pub peak_dbfs: Option<f64>,
    /// Median fundamental frequency of the voiced frames, in Hz.
    pub median_f0_hz: Option<f64>,
    /// How many frames the median was built from (0 when no pitch was found).
    pub voiced_frames: usize,
}

/// Measure one sample file against the passage that was sent to the engine.
pub fn measure_file(path: &Path, chars: usize) -> Result<Sample> {
    let (sample_rate, samples) = read_mono(path)?;
    if samples.is_empty() || sample_rate == 0 {
        bail!("{} holds no audio", path.display());
    }
    let seconds = samples.len() as f64 / sample_rate as f64;
    let level = crate::loudness::measure_speech(&samples, sample_rate);
    let chars_per_second = if seconds > 0.0 && chars > 0 {
        chars as f64 / seconds
    } else {
        0.0
    };
    let pitch = median_f0_hz(&samples, sample_rate);
    Ok(Sample {
        seconds,
        chars_per_second,
        level_dbfs: level.rms_dbfs,
        peak_dbfs: level.peak_dbfs,
        median_f0_hz: pitch.as_ref().map(|p| p.0),
        voiced_frames: pitch.map(|p| p.1).unwrap_or(0),
    })
}

/// Median fundamental frequency of the voiced frames, plus how many frames it
/// came from. `None` when the signal holds no voiced speech.
pub fn median_f0_hz(samples: &[i16], sample_rate: u32) -> Option<(f64, usize)> {
    if samples.is_empty() || sample_rate == 0 {
        return None;
    }
    let factor = ((sample_rate as f64 / ANALYSIS_RATE_HZ).round() as usize).max(1);
    let rate = sample_rate as f64 / factor as f64;
    // Decimation with a box average over the same span: a crude anti-alias
    // filter, enough to keep the periodicity of a voice intact.
    let reduced: Vec<f64> = samples .chunks(factor) .map(|chunk| chunk.iter().map(|s| *s as f64).sum::<f64>() / chunk.len() as f64) .collect();

    let window = ((rate * WINDOW_SECONDS) as usize).max(64);
    let hop = ((rate * HOP_SECONDS) as usize).max(window / 2);
    let lag_min = (rate / MAX_F0_HZ).floor().max(1.0) as usize;
    let lag_max = (rate / MIN_F0_HZ).ceil() as usize;
    if reduced.len() < window || window <= lag_max + 2 {
        return None;
    }

    // First pass: the energy of every frame, so the pauses can be told apart
    // from the speech before spending anything on the autocorrelation.
    let starts: Vec<usize> = (0..=reduced.len() - window).step_by(hop).collect();
    let energies: Vec<f64> = starts .iter() .map(|start| reduced[*start..start + window].iter().map(|v| v * v).sum()) .collect();
    let loudest = energies.iter().cloned().fold(0.0_f64, f64::max);
    if loudest <= 0.0 {
        return None;
    }
    let threshold = loudest * 10f64.powf(-SILENCE_DB_BELOW_PEAK / 10.0);

    // Second pass: the pitch of the frames that carry speech.
    let mut pitches: Vec<f64> = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        if energies[index] < threshold {
            continue;
        }
        let frame = &reduced[*start..start + window];
        if let Some(f0) = frame_pitch(frame, rate, lag_min, lag_max) {
            pitches.push(f0);
        }
    }
    if pitches.len() < MIN_VOICED_FRAMES {
        return None;
    }
    // One or two spurious frames must not decide: the median ignores them.
    pitches.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = pitches.len() / 2;
    let median = if pitches.len() % 2 == 0 {
        (pitches[mid - 1] + pitches[mid]) / 2.0
    } else {
        pitches[mid]
    };
    Some((median, pitches.len()))
}

/// Pitch of one frame, by normalised autocorrelation: the **first** lag whose
/// correlation with itself is close to the best one, because a periodic signal
/// correlates just as well at twice its period and picking the strongest would
/// report a voice an octave too low (measured on a 220 Hz tone: 110 Hz). Refined
/// with a parabola through the neighbouring lags, so the answer is not quantised
/// to the sample grid.
fn frame_pitch(frame: &[f64], rate: f64, lag_min: usize, lag_max: usize) -> Option<f64> {
    let n = frame.len();
    let lag_max = lag_max.min(n.saturating_sub(2));
    if lag_max <= lag_min {
        return None;
    }
    let mut strongest = (0usize, f64::MIN);
    let mut scores = Vec::with_capacity(lag_max - lag_min + 1);
    for lag in lag_min..=lag_max {
        let count = n - lag;
        let mut product = 0.0_f64;
        let mut energy_a = 0.0_f64;
        let mut energy_b = 0.0_f64;
        for i in 0..count {
            product += frame[i] * frame[i + lag];
            energy_a += frame[i] * frame[i];
            energy_b += frame[i + lag] * frame[i + lag];
        }
        let denominator = (energy_a * energy_b).sqrt();
        let score = if denominator > 0.0 {
            product / denominator
        } else {
            0.0
        };
        scores.push(score);
        if score > strongest.1 {
            strongest = (lag, score);
        }
    }
    let strongest_score = strongest.1;
    if strongest_score < VOICING_THRESHOLD {
        return None;
    }
    // A peak within 10% of the strongest is the same period seen at half the
    // lag: take the earliest of them, which is the fundamental.
    let floor = (strongest_score * 0.9).max(VOICING_THRESHOLD);
    let mut offset = strongest.0 - lag_min;
    for i in 1..scores.len().saturating_sub(1) {
        if scores[i] >= floor && scores[i] >= scores[i - 1] && scores[i] >= scores[i + 1] {
            offset = i;
            break;
        }
    }
    let lag = offset + lag_min;
    // Parabolic refinement over the three points around the peak.
    let refined = if offset > 0 && offset + 1 < scores.len() {
        let left = scores[offset - 1];
        let centre = scores[offset];
        let right = scores[offset + 1];
        let denominator = left - 2.0 * centre + right;
        if denominator.abs() > f64::EPSILON {
            let delta = 0.5 * (left - right) / denominator;
            lag as f64 + delta.clamp(-0.5, 0.5)
        } else {
            lag as f64
        }
    } else {
        lag as f64
    };
    if refined <= 0.0 {
        return None;
    }
    let f0 = rate / refined;
    if (MIN_F0_HZ..=MAX_F0_HZ).contains(&f0) {
        Some(f0)
    } else {
        None
    }
}

/// Read a PCM WAV as mono 16-bit samples, whatever the channel count or bit
/// depth the engine chose. `loudness` keeps its own strict reader on purpose
/// (it rewrites files, so it must refuse anything it cannot write back as it
/// was); here the file is only listened to, so a stereo or 24-bit file is
/// welcome.
fn read_mono(path: &Path) -> Result<(u32, Vec<i16>)> {
    let mut reader = hound::WavReader::open(path) .with_context(|| format!("cannot read {}", path.display()))?;
    let spec = reader.spec();
    // OuteTTS writes its blocks as 32-bit float (the DAC decoder outputs floats),
    // so refusing anything but integer PCM left the one engine whose auditions
    // matter most — the profiles are the only voices it has — without measures.
    if spec.sample_format == hound::SampleFormat::Float && spec.bits_per_sample == 32 {
        let channels = spec.channels.max(1) as usize;
        let mut mono: Vec<i16> = Vec::new();
        let mut accumulator = 0.0_f64;
        let mut index = 0usize;
        for sample in reader.samples::<f32>() {
            let value = sample.with_context(|| format!("cannot read {}", path.display()))?;
            accumulator += value as f64;
            index += 1;
            if index == channels {
                let averaged = accumulator / channels as f64 * 32767.0;
                mono.push(averaged.clamp(-32768.0, 32767.0) as i16);
                accumulator = 0.0;
                index = 0;
            }
        }
        return Ok((spec.sample_rate, mono));
    }
    if spec.sample_format != hound::SampleFormat::Int {
        bail!(
            "{} is not integer or 32-bit float PCM: casting samples are measured on those formats only",
            path.display() );
    }
    let bits = spec.bits_per_sample;
    if !(bits == 16 || bits == 24 || bits == 32) {
        bail!("{} is {bits}-bit: unsupported for measurement", path.display());
    }
    let scale = 32767.0 / ((1i64 << (bits - 1)) as f64);
    let channels = spec.channels.max(1) as usize;
    let mut mono: Vec<i16> = Vec::new();
    let mut accumulator = 0.0_f64;
    let mut index = 0usize;
    for sample in reader.samples::<i32>() {
        let value = sample.with_context(|| format!("cannot read {}", path.display()))?;
        accumulator += value as f64 * scale;
        index += 1;
        if index == channels {
            let averaged = accumulator / channels as f64;
            mono.push(averaged.clamp(-32768.0, 32767.0) as i16);
            accumulator = 0.0;
            index = 0;
        }
    }
    Ok((spec.sample_rate, mono))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tone(hz: f64, seconds: f64, rate: u32, amplitude: f64) -> Vec<i16> {
        let count = (seconds * rate as f64) as usize;
        (0..count) .map(|i| {
                let t = i as f64 / rate as f64;
                (amplitude * (2.0 * std::f64::consts::PI * hz * t).sin()) as i16
            }) .collect()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("abg-audition-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_wav(path: &Path, samples: &[i16], rate: u32, channels: u16) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for sample in samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn a_tone_reports_its_own_pitch() {
        let samples = tone(200.0, 1.0, 44_100, 12_000.0);
        let (f0, frames) = median_f0_hz(&samples, 44_100).expect("a 200 Hz tone has a pitch");
        assert!((f0 - 200.0).abs() < 10.0, "measured {f0} Hz");
        assert!(frames >= MIN_VOICED_FRAMES, "{frames} frames");
    }

    #[test]
    fn a_lower_voice_measures_lower() {
        let low = median_f0_hz(&tone(110.0, 1.0, 44_100, 12_000.0), 44_100).unwrap().0;
        let high = median_f0_hz(&tone(220.0, 1.0, 44_100, 12_000.0), 44_100).unwrap().0;
        assert!(low < high, "{low} vs {high}");
        assert!((low - 110.0).abs() < 8.0, "measured {low} Hz");
        assert!((high - 220.0).abs() < 12.0, "measured {high} Hz");
    }

    #[test]
    fn silence_has_no_pitch() {
        let samples = vec![0i16; 44_100];
        assert!(median_f0_hz(&samples, 44_100).is_none());
    }

    #[test]
    fn noise_has_no_pitch() {
        // Deterministic pseudo-random noise: no periodicity, so no fundamental.
        let mut state = 123_456_789u32;
        let samples: Vec<i16> = (0..44_100) .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((state >> 16) as i32 - 32_768) as i16 / 2
            }) .collect();
        assert!(median_f0_hz(&samples, 44_100).is_none());
    }

    #[test]
    fn a_sample_file_reports_duration_rate_and_pitch() {
        let dir = temp_dir("measure");
        let path = dir.join("candidate.wav");
        write_wav(&path, &tone(180.0, 1.5, 44_100, 10_000.0), 44_100, 1);
        let sample = measure_file(&path, 24).expect("a readable WAV measures");
        assert!((sample.seconds - 1.5).abs() < 0.01, "{}", sample.seconds);
        assert!(
            (sample.chars_per_second - 16.0).abs() < 0.2,
            "{}",
            sample.chars_per_second );
        assert!((sample.median_f0_hz.unwrap() - 180.0).abs() < 10.0);
        assert!(sample.level_dbfs.unwrap() < 0.0);
        assert!(sample.peak_dbfs.unwrap() > sample.level_dbfs.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stereo_file_is_mixed_down_and_still_measured() {
        let dir = temp_dir("stereo");
        let path = dir.join("stereo.wav");
        let mono = tone(150.0, 1.0, 24_000, 9_000.0);
        let mut interleaved = Vec::with_capacity(mono.len() * 2);
        for sample in &mono {
            interleaved.push(*sample);
            interleaved.push(*sample);
        }
        write_wav(&path, &interleaved, 24_000, 2);
        let sample = measure_file(&path, 50).expect("a stereo WAV measures");
        assert!((sample.seconds - 1.0).abs() < 0.02, "{}", sample.seconds);
        assert!((sample.median_f0_hz.unwrap() - 150.0).abs() < 8.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_file_is_an_error() {
        let dir = temp_dir("empty");
        let path = dir.join("empty.wav");
        write_wav(&path, &[], 24_000, 1);
        assert!(measure_file(&path, 100).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}