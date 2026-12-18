//! Level matching across the blocks of one chapter.
//!
//! Measured on a two-voice demo: ZONOS3-Mini keeps the
//! timbre from block to block, but the mean volume wanders by almost 4 dB while
//! the peaks stay within 1 dB. A listener hears that as "the mix changed".
//!
//! The fix is deliberately conservative: one **linear gain per block** towards a
//! common target, never compression, never EBU R128 (which would reshape the
//! dynamics by design). Gains are matched only inside a group of blocks that
//! share speaker and direction, so a whispered or shouted passage keeps the
//! loudness its direction asked for.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Never let a block peak above this after the gain.
pub const PEAK_CEILING_DBFS: f64 = -1.0;
/// Below this a block is treated as having no words and left untouched.
const SILENCE_FLOOR_DBFS: f64 = -60.0;

#[derive(Debug, Clone, Copy)]
pub struct Level {
    pub rms_dbfs: Option<f64>,
    pub peak_dbfs: Option<f64>,
}

impl Level {
    fn speaks(&self) -> bool {
        self.rms_dbfs
            .map(|rms| rms > SILENCE_FLOOR_DBFS)
            .unwrap_or(false)
    }
}

fn db(value: f64) -> Option<f64> {
    if value <= 0.0 {
        None
    } else {
        Some(20.0 * (value / 32768.0).log10())
    }
}

/// RMS and peak of 16-bit samples, in dBFS.
pub fn measure(samples: &[i16]) -> Level {
    if samples.is_empty() {
        return Level {
            rms_dbfs: None,
            peak_dbfs: None,
        };
    }
    let sum_squares: f64 = samples
        .iter()
        .map(|s| {
            let v = *s as f64;
            v * v
        })
        .sum();
    let rms = (sum_squares / samples.len() as f64).sqrt();
    let peak = samples
        .iter()
        .map(|s| (*s as f64).abs())
        .fold(0.0_f64, f64::max);
    Level {
        rms_dbfs: db(rms),
        peak_dbfs: db(peak),
    }
}

/// RMS and peak measured over the frames that actually carry speech.
///
/// Averaging the whole buffer counts pauses as silence and reports a lower
/// level: two blocks with the same speech but different pauses then look
/// different, which is exactly the artefact that produced a misleading 4.7 dB
/// "jump" on. Frames within 20 dB of the loudest one are kept.
pub fn measure_speech(samples: &[i16], sample_rate: u32) -> Level {
    if samples.is_empty() {
        return Level { rms_dbfs: None, peak_dbfs: None };
    }
    let frame = ((sample_rate as f64 * 0.02) as usize).max(64);
    let mut kept: Vec<f64> = Vec::new();
    let mut loudest = 0.0_f64;
    for chunk in samples.chunks(frame) {
        let sum: f64 = chunk.iter().map(|s| (*s as f64) * (*s as f64)).sum();
        let rms = (sum / chunk.len() as f64).sqrt();
        loudest = loudest.max(rms);
        kept.push(rms);
    }
    if loudest <= 0.0 {
        return Level { rms_dbfs: None, peak_dbfs: None };
    }
    let threshold = loudest * 10f64.powf(-20.0 / 20.0);
    let speech: Vec<f64> = kept.into_iter().filter(|r| *r >= threshold).collect();
    if speech.is_empty() {
        return Level { rms_dbfs: None, peak_dbfs: None };
    }
    let mean_square: f64 = speech.iter().map(|r| r * r).sum::<f64>() / speech.len() as f64;
    Level {
        rms_dbfs: db(mean_square.sqrt()),
        peak_dbfs: db(samples.iter().map(|s| (*s as f64).abs()).fold(0.0, f64::max)),
    }
}

/// Gains that bring every block to the book's own target, with no grouping and
/// the usual peak ceiling. `None` means "leave this block alone".
pub fn match_gains_to_target(levels: &[Level], target_dbfs: f64) -> Vec<Option<f64>> {
    let mut gains: Vec<Option<f64>> = vec![None; levels.len()];
    for (index, level) in levels.iter().enumerate() {
        let Some(rms) = level.rms_dbfs else { continue };
        if !level.speaks() {
            continue;
        }
        let ceiling = level
            .peak_dbfs
            .map(|peak| PEAK_CEILING_DBFS - peak)
            .unwrap_or(0.0);
        gains[index] = Some((target_dbfs - rms).min(ceiling));
    }
    gains
}

/// Match a chapter's blocks to the book target, in place, using the speech-only
/// level. Returns the same report shape as `normalise_in_place`.
pub fn normalise_to_target(
    paths: &[PathBuf],
    target_dbfs: f64,
) -> Result<Option<LoudnessReport>> {
    if paths.len() < 2 {
        return Ok(None);
    }
    let mut read = Vec::with_capacity(paths.len());
    let mut levels = Vec::with_capacity(paths.len());
    for path in paths {
        match read_mono_16bit(path) {
            Ok(Some((spec, samples))) => {
                levels.push(measure_speech(&samples, spec.sample_rate));
                read.push(Some((spec, samples)));
            }
            _ => {
                levels.push(Level { rms_dbfs: None, peak_dbfs: None });
                read.push(None);
            }
        }
    }
    let gains = match_gains_to_target(&levels, target_dbfs);
    let skipped = read.iter().filter(|r| r.is_none()).count();
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut peak_after = f64::NEG_INFINITY;
    let mut touched = 0usize;
    for (index, gain) in gains.iter().enumerate() {
        let Some(level) = levels[index].rms_dbfs else { continue };
        before.push(level);
        after.push(level + gain.unwrap_or(0.0));
        let applied = gain.unwrap_or(0.0);
        let factor = 10f64.powf(applied / 20.0);
        if let Some((spec, samples)) = read[index].as_mut() {
            if applied.abs() >= 0.01 {
                for sample in samples.iter_mut() {
                    let scaled = (*sample as f64 * factor).round();
                    *sample = scaled.clamp(i16::MIN as f64, i16::MAX as f64) as i16;
                }
                write_mono_16bit(&paths[index], spec, samples)?;
                touched += 1;
            }
            if let Some(peak) = levels[index].peak_dbfs {
                peak_after = peak_after.max(peak + applied);
            }
        }
    }
    if touched == 0 && skipped == 0 {
        return Ok(None);
    }
    let spread = |v: &[f64]| {
        v.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
            - v.iter().cloned().fold(f64::INFINITY, f64::min)
    };
    Ok(Some(LoudnessReport {
        blocks: before.len(),
        groups: 1,
        spread_before_db: round1(spread(&before)),
        spread_after_db: round1(spread(&after)),
        peak_after_dbfs: round1(peak_after),
        skipped,
    }))
}

/// Apply the book's level to the blocks of one chapter, reporting through the
/// generation's progress line.
///
/// This is the call every engine's `synthesize_book` makes just before the
/// merge: the level is a property of the finished file, not of the model, so
/// nothing here depends on the engine. A levelling problem is logged and never
/// raised: the audio exists already, and losing a chapter over a gain would be
/// worse than the drift it fixes.
pub fn match_chapter_blocks(
    paths: &[PathBuf],
    target_dbfs: f64,
    progress: &mut Option<Box<dyn FnMut(&str) + Send>>,
) {
    if paths.len() < 2 {
        return;
    }
    match normalise_to_target(paths, target_dbfs) {
        Ok(Some(report)) => {
            if let Some(cb) = progress.as_deref_mut() {
                cb(&report.to_string());
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!("loudness matching skipped: {e:#}");
        }
    }
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        Some((values[mid - 1] + values[mid]) / 2.0)
    } else {
        Some(values[mid])
    }
}

/// One gain per block (dB) so every block of a group lands on the group's median
/// RMS, capped so peaks stay at or below [`PEAK_CEILING_DBFS`].
///
/// `groups[i]` is the group of block `i`: blocks outside the same group are
/// never matched against each other. `None` means "leave this block alone"
/// (silent block, unreadable file, or a group too small to match).
pub fn match_gains(levels: &[Level], groups: &[usize]) -> Vec<Option<f64>> {
    let mut gains: Vec<Option<f64>> = vec![None; levels.len()];
    let mut seen: Vec<usize> = Vec::new();
    for group in groups {
        if !seen.contains(group) {
            seen.push(*group);
        }
    }
    for group in seen {
        let members: Vec<usize> = levels
            .iter()
            .enumerate()
            .filter(|(i, level)| groups.get(*i) == Some(&group) && level.speaks())
            .map(|(i, _)| i)
            .collect();
        if members.len() < 2 {
            continue;
        }
        let rms_values: Vec<f64> = members
            .iter()
            .filter_map(|i| levels[*i].rms_dbfs)
            .collect();
        let Some(target) = median(rms_values) else {
            continue;
        };
        for index in members {
            let level = levels[index];
            let Some(rms) = level.rms_dbfs else { continue };
            let wanted = target - rms;
            let ceiling = level
                .peak_dbfs
                .map(|peak| PEAK_CEILING_DBFS - peak)
                .unwrap_or(0.0);
            let gain = wanted.min(ceiling);
            // A gain above the ceiling would clip; a gain below is expected.
            gains[index] = Some(gain);
        }
    }
    gains
}

/// What the progress line reports.
#[derive(Debug, Clone)]
pub struct LoudnessReport {
    pub blocks: usize,
    pub groups: usize,
    pub spread_before_db: f64,
    pub spread_after_db: f64,
    pub peak_after_dbfs: f64,
    /// Blocks whose format this module does not touch (not mono 16-bit). They
    /// are left exactly as the engine wrote them, and said out loud instead of
    /// disappearing from the count.
    pub skipped: usize,
}

impl std::fmt::Display for LoudnessReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Loudness: {} blocks matched in {} groups, spread {:.1} dB -> {:.1} dB, peak {:.1} dBFS",
            self.blocks, self.groups, self.spread_before_db, self.spread_after_db, self.peak_after_dbfs
        )?;
        if self.skipped > 0 {
            write!(
                f,
                ", {} block(s) left untouched (not mono 16-bit)",
                self.skipped
            )?;
        }
        Ok(())
    }
}

fn read_mono_16bit(path: &Path) -> Result<Option<(hound::WavSpec, Vec<i16>)>> {
    let reader = hound::WavReader::open(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let spec = reader.spec();
    if spec.channels != 1 || spec.bits_per_sample != 16 {
        return Ok(None);
    }
    if spec.sample_format != hound::SampleFormat::Int {
        return Ok(None);
    }
    let samples: Vec<i16> = reader
        .into_samples::<i16>()
        .filter_map(|s| s.ok())
        .collect();
    Ok(Some((spec, samples)))
}

fn write_mono_16bit(path: &Path, spec: &hound::WavSpec, samples: &[i16]) -> Result<()> {
    let mut writer = hound::WavWriter::create(path, *spec)
        .with_context(|| format!("cannot rewrite {}", path.display()))?;
    for sample in samples {
        writer.write_sample(*sample)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Rewrite a chapter's blocks with their matching gains. Returns `None` when
/// there is nothing to do (fewer than two blocks, or nothing measurable).
pub fn normalise_in_place(paths: &[PathBuf], groups: &[usize]) -> Result<Option<LoudnessReport>> {
    if paths.len() < 2 {
        return Ok(None);
    }
    let mut read = Vec::with_capacity(paths.len());
    let mut levels = Vec::with_capacity(paths.len());
    for path in paths {
        match read_mono_16bit(path) {
            Ok(Some((spec, samples))) => {
                levels.push(measure(&samples));
                read.push(Some((spec, samples)));
            }
            Ok(None) | Err(_) => {
                levels.push(Level {
                    rms_dbfs: None,
                    peak_dbfs: None,
                });
                read.push(None);
            }
        }
    }

    let gains = match_gains(&levels, groups);
    let mut spreads_before: Vec<f64> = Vec::new();
    let mut spreads_after: Vec<f64> = Vec::new();
    let mut peak_after = f64::NEG_INFINITY;
    let mut touched = 0usize;

    for (index, gain) in gains.iter().enumerate() {
        let Some(level) = levels[index].rms_dbfs else { continue };
        spreads_before.push(level);
        let applied = gain.unwrap_or(0.0);
        spreads_after.push(level + applied);
        if applied != 0.0 && read[index].is_some() {
            touched += 1;
        }
    }
    if spreads_before.len() < 2 {
        return Ok(None);
    }
    let skipped = read.iter().filter(|r| r.is_none()).count();

    for (index, gain) in gains.iter().enumerate() {
        let factor = 10f64.powf(gain.unwrap_or(0.0) / 20.0);
        let Some((spec, samples)) = read[index].as_mut() else {
            continue;
        };
        if gain.map(|g| g.abs() < 0.01).unwrap_or(true) {
            // Nothing worth rewriting: keep the file as the engine wrote it.
            if let Some(peak) = levels[index].peak_dbfs {
                peak_after = peak_after.max(peak);
            }
            continue;
        }
        for sample in samples.iter_mut() {
            let scaled = (*sample as f64 * factor).round();
            *sample = scaled.clamp(i16::MIN as f64, i16::MAX as f64) as i16;
        }
        write_mono_16bit(&paths[index], spec, samples)?;
        if let Some(peak) = levels[index].peak_dbfs {
            peak_after = peak_after.max(peak + gain.unwrap_or(0.0));
        }
    }

    let spread = |values: &[f64]| -> f64 {
        let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
        max - min
    };
    let mut unique_groups: Vec<usize> = groups.to_vec();
    unique_groups.sort_unstable();
    unique_groups.dedup();

    if touched == 0 {
        return Ok(None);
    }
    Ok(Some(LoudnessReport {
        blocks: spreads_before.len(),
        groups: unique_groups.len(),
        spread_before_db: round1(spread(&spreads_before)),
        spread_after_db: round1(spread(&spreads_after)),
        peak_after_dbfs: round1(peak_after),
        skipped,
    }))
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

#[cfg(all(test, feature = "local-tests"))]
#[path = "../../AudiobookGenerator-Tests/rust/loudness_tests.rs"]
mod tests;
