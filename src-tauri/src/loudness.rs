//! Level matching across the blocks of one chapter.
//!
//! Measured on 2026-12-08 with Carlo's two-voice demo: ZONOS3-Mini keeps the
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
/// "jump" on 2026-12-08. Frames within 20 dB of the loudest one are kept.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(dir: &Path, name: &str, amplitude: i16, len: usize) -> PathBuf {
        let path = dir.join(name);
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 24_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..len {
            // A square-ish signal keeps the RMS predictable.
            let value = if i % 2 == 0 { amplitude } else { -amplitude };
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
        path
    }

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("abg-loud-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn measuring_a_known_signal_gives_the_expected_dbfs() {
        // Full-scale square wave: RMS = 32767, i.e. ~0 dBFS.
        let samples = vec![32767i16, -32767, 32767, -32767];
        let level = measure(&samples);
        assert!((level.rms_dbfs.unwrap() - 0.0).abs() < 0.1, "{:?}", level);
        assert!((level.peak_dbfs.unwrap() - 0.0).abs() < 0.1, "{:?}", level);

        // Half amplitude: ~ -6 dBFS RMS.
        let samples = vec![16384i16, -16384, 16384, -16384];
        let level = measure(&samples);
        assert!((level.rms_dbfs.unwrap() + 6.0).abs() < 0.2, "{:?}", level);

        // Silence has no level at all.
        let level = measure(&[0i16, 0, 0, 0]);
        assert!(level.rms_dbfs.is_none(), "{:?}", level);
        assert!(!level.speaks());
    }

    #[test]
    fn a_quiet_and_a_loud_block_in_one_group_are_matched() {
        let quiet = measure(&vec![2000i16; 100]);
        let loud = measure(&vec![16000i16; 100]);
        let gains = match_gains(&[quiet, loud], &[0, 0]);
        // The intended outcome: the quiet block rises, the loud one falls a bit,
        // and both end up at the same level (the median of the two).
        assert!(gains[0].unwrap() > 5.0, "{gains:?}");
        assert!(gains[1].unwrap() < 0.0, "{gains:?}");
        let after_quiet = quiet.rms_dbfs.unwrap() + gains[0].unwrap();
        let after_loud = loud.rms_dbfs.unwrap() + gains[1].unwrap();
        assert!((after_quiet - after_loud).abs() < 0.5, "{after_quiet} vs {after_loud}");
    }

    #[test]
    fn the_gain_never_pushes_a_peak_above_the_ceiling() {
        // A block that is quiet on average but already has a hot peak: raising
        // it to the median would clip, so the gain is capped.
        let mut samples = vec![300i16; 100];
        samples[10] = 32000;
        let level = measure(&samples);
        let other = measure(&vec![12000i16; 100]);
        let gains = match_gains(&[level, other], &[0, 0]);
        let gain = gains[0].unwrap();
        assert!(
            level.peak_dbfs.unwrap() + gain <= PEAK_CEILING_DBFS + 0.01,
            "peak {} + gain {gain}",
            level.peak_dbfs.unwrap()
        );
    }

    #[test]
    fn a_block_that_is_not_mono_16bit_is_left_untouched_and_counted() {
        let d = dir("stereo");
        let quiet = wav(&d, "quiet.wav", 2000, 4000);
        let loud = wav(&d, "loud.wav", 12000, 4000);
        let stereo = d.join("stereo.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 24_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&stereo, spec).unwrap();
        for _ in 0..2000 {
            writer.write_sample(1000i16).unwrap();
            writer.write_sample(1000i16).unwrap();
        }
        writer.finalize().unwrap();
        let before = std::fs::read(&stereo).unwrap();

        let report = normalise_to_target(&[quiet, loud, stereo.clone()], -20.0)
            .unwrap()
            .expect("the two mono blocks are measurable");
        assert_eq!(report.blocks, 2, "{report}");
        assert_eq!(report.skipped, 1, "{report}");
        assert!(report.to_string().contains("left untouched"), "{report}");
        assert_eq!(
            std::fs::read(&stereo).unwrap(),
            before,
            "a block this module cannot read must never be rewritten"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn blocks_in_different_groups_are_never_matched_against_each_other() {
        let soft = measure(&vec![1500i16; 100]);
        let loud = measure(&vec![15000i16; 100]);
        // Two groups of one block each: nothing to match, both untouched.
        let gains = match_gains(&[soft, loud], &[0, 1]);
        assert_eq!(gains, vec![None, None]);
    }

    #[test]
    fn a_silent_block_is_left_alone() {
        let silent = measure(&[0i16; 100]);
        let loud = measure(&vec![12000i16; 100]);
        let gains = match_gains(&[silent, loud], &[0, 0]);
        assert!(gains[0].is_none());
        assert!(gains[1].is_none(), "a lone speaking block has nothing to match");
    }

    #[test]
    fn normalising_rewrites_the_files_and_reports_the_spread() {
        let dir = dir("inplace");
        let quiet = wav(&dir, "a.wav", 1200, 2000);
        let loud = wav(&dir, "b.wav", 12000, 2000);
        let report = normalise_in_place(&[quiet.clone(), loud.clone()], &[0, 0])
            .unwrap()
            .expect("two speaking blocks must be matched");
        assert!(report.spread_before_db > 15.0, "{report}");
        assert!(report.spread_after_db < 0.5, "{report}");
        assert!(report.peak_after_dbfs <= PEAK_CEILING_DBFS + 0.01, "{report}");
        assert_eq!(report.blocks, 2);
        assert_eq!(report.groups, 1);

        // The files really changed, and they now measure the same.
        let a = read_mono_16bit(&quiet).unwrap().unwrap().1;
        let b = read_mono_16bit(&loud).unwrap().unwrap().1;
        let sa = measure(&a).rms_dbfs.unwrap();
        let sb = measure(&b).rms_dbfs.unwrap();
        assert!((sa - sb).abs() < 0.5, "{sa} vs {sb}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_single_block_chapter_is_not_touched() {
        let dir = dir("single");
        let only = wav(&dir, "a.wav", 5000, 1000);
        let before = std::fs::read(&only).unwrap();
        assert!(normalise_in_place(&[only.clone()], &[0]).unwrap().is_none());
        assert_eq!(std::fs::read(&only).unwrap(), before, "the file must be untouched");
        std::fs::remove_dir_all(&dir).ok();
    }
}